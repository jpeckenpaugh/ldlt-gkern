"""Repository-level contract checks for root artifacts, config, and pins."""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path

import pytest

from conftest import REPO_ROOT, load_json, run_command

CONFIG_PATH = REPO_ROOT / "config" / "default.json"
SCHEMA_PATH = REPO_ROOT / "config" / "default.schema.json"

SECRET_PATTERNS = [
    re.compile(r"sk-(?:proj-)?[A-Za-z0-9_-]{16,}"),
    re.compile(r"github_pat_[A-Za-z0-9_]{20,}"),
    re.compile(r"ghp_[A-Za-z0-9]{20,}"),
    re.compile(r"xox[baprs]-[A-Za-z0-9-]{10,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"Bearer\s+[A-Za-z0-9._-]{12,}"),
]


# ---------------------------------------------------------------------------
# Minimal JSON Schema (draft 2020-12 subset) validator, stdlib only.
# ---------------------------------------------------------------------------

def _type_ok(value, expected: str) -> bool:
    if expected == "object":
        return isinstance(value, dict)
    if expected == "array":
        return isinstance(value, list)
    if expected == "string":
        return isinstance(value, str)
    if expected == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected == "boolean":
        return isinstance(value, bool)
    if expected == "null":
        return value is None
    return True


def _resolve_ref(root_schema, ref: str):
    assert ref.startswith("#/"), f"unsupported external $ref: {ref}"
    node = root_schema
    for part in ref[2:].split("/"):
        node = node[part.replace("~1", "/").replace("~0", "~")]
    return node


def _validate(value, schema, root_schema, path="$") -> list[str]:
    if not isinstance(schema, dict):
        return []
    errors: list[str] = []

    if "$ref" in schema:
        try:
            resolved = _resolve_ref(root_schema, schema["$ref"])
        except Exception as exc:  # pragma: no cover - defensive
            return [f"{path}: cannot resolve $ref {schema['$ref']}: {exc}"]
        errors.extend(_validate(value, resolved, root_schema, path))
        # A sibling description does not alter validation; other siblings are rare here.
        schema = {k: v for k, v in schema.items() if k != "$ref"}

    if "type" in schema:
        types = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        if not any(_type_ok(value, t) for t in types):
            return errors + [f"{path}: expected type {schema['type']}, got {type(value).__name__}"]

    if "const" in schema:
        expected = schema["const"]
        if value != expected or type(value) is not type(expected):
            errors.append(f"{path}: expected const {expected!r}, got {value!r}")

    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{path}: {value!r} not in enum {schema['enum']!r}")

    if isinstance(value, str):
        if "minLength" in schema and len(value) < schema["minLength"]:
            errors.append(f"{path}: shorter than minLength {schema['minLength']}")
        if "pattern" in schema and re.search(schema["pattern"], value) is None:
            errors.append(f"{path}: does not match pattern {schema['pattern']!r}")

    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if "minimum" in schema and value < schema["minimum"]:
            errors.append(f"{path}: below minimum {schema['minimum']}")

    if isinstance(value, dict):
        for key in schema.get("required", []):
            if key not in value:
                errors.append(f"{path}: missing required key {key!r}")
        props = schema.get("properties", {})
        for key, sub in props.items():
            if key in value:
                errors.extend(_validate(value[key], sub, root_schema, f"{path}.{key}"))
        if schema.get("additionalProperties") is False:
            extra = sorted(set(value) - set(props))
            if extra:
                errors.append(f"{path}: unexpected additional properties {extra}")

    if isinstance(value, list):
        if "items" in schema:
            for idx, item in enumerate(value):
                errors.extend(_validate(item, schema["items"], root_schema, f"{path}[{idx}]"))
        if "contains" in schema:
            if not any(not _validate(item, schema["contains"], root_schema, path) for item in value):
                errors.append(f"{path}: array does not contain required element shape")

    return errors


def test_required_root_artifacts_exist():
    required_files = [
        "README.md",
        "pyproject.toml",
        "uv.lock",
        "config/default.json",
        "config/default.schema.json",
        "config/README.md",
        "Dockerfile",
        ".gitignore",
        ".python-version",
        "rust-toolchain.toml",
        ".nvmrc",
        "Makefile",
    ]
    missing = [rel for rel in required_files if not (REPO_ROOT / rel).is_file()]
    assert not missing, f"missing required root artifacts: {missing}"

    readme = (REPO_ROOT / "README.md").read_text(encoding="utf-8")
    assert len(readme.strip()) >= 300, "README.md is unexpectedly empty/short"
    assert "uv run pytest -v" in readme, "README must document canonical test command"

    dockerfile = (REPO_ROOT / "Dockerfile").read_text(encoding="utf-8")
    assert re.search(r"^\s*FROM\s+\S+", dockerfile, re.MULTILINE), "Dockerfile lacks FROM"
    assert re.search(r"^\s*CMD\b|^\s*ENTRYPOINT\b", dockerfile, re.MULTILINE), (
        "Dockerfile lacks CMD/ENTRYPOINT"
    )

    ignore = (REPO_ROOT / ".gitignore").read_text(encoding="utf-8").splitlines()
    for pattern in (".venv/", "target/", "__pycache__/"):
        assert pattern in ignore, f".gitignore missing {pattern!r}"

    workflows = sorted(
        p for p in (REPO_ROOT / ".github" / "workflows").glob("*")
        if p.is_file() and p.suffix in {".yml", ".yaml"}
    )
    assert workflows, "no CI workflow found under .github/workflows/"
    workflow_text = "\n".join(p.read_text(encoding="utf-8") for p in workflows)
    assert "uv run pytest -v" in workflow_text or "pytest -v" in workflow_text, (
        "CI workflow does not run rooted pytest suite"
    )
    assert "phase2" in workflow_text and "phase3" in workflow_text, (
        "CI workflow does not reference phase2/phase3 gates"
    )


def test_default_config_matches_schema_and_contract():
    assert CONFIG_PATH.is_file(), "config/default.json is missing"
    assert SCHEMA_PATH.is_file(), "config/default.schema.json is missing"

    config = load_json(CONFIG_PATH)
    schema = load_json(SCHEMA_PATH)
    assert isinstance(config, dict)
    assert isinstance(schema, dict)
    assert schema.get("$schema") == "https://json-schema.org/draft/2020-12/schema"

    errors = _validate(config, schema, schema)
    assert not errors, "config/default.json violates schema:\n" + "\n".join(errors)

    # Canonical root test command.
    assert config["commands"]["test"] == "uv run pytest -v"
    assert config["commands"]["root_tests"] == "uv run pytest -v"
    assert config["phases"]["phase1"]["command"] == "python3 phase1/conformance/run_conformance.py"
    assert config["phases"]["phase2"]["command"] == "bash phase2/ci/check_phase2.sh"
    assert config["phases"]["phase3"]["command"] == "bash phase3/ci/check_phase3.sh"

    # Honest deferred eval + offline defaults.
    assert config["llm_eval"]["status"] == "DEFERRED_NO_ENDPOINT"
    assert config["llm_eval"]["model_calls"] is False
    assert config["llm_eval"]["model_calls_made"] == 0
    assert config["llm_eval"]["baseline"] is None
    assert config["security"]["network"]["offline"] is True
    assert config["security"]["network"]["allow_network"] is False
    assert config["security"]["network"]["model_calls"] is False
    assert config["security"]["secrets"]["in_config"] is False

    # No absolute/home paths embedded in the committed config.
    raw = json.dumps(config, sort_keys=True)
    assert "/Users/" not in raw and "/home/" not in raw, "absolute host path in config/default.json"


def test_config_referenced_artifacts_exist():
    config = load_json(CONFIG_PATH)
    artifacts = config["artifacts"]

    referenced: list[str] = []
    for group in ("reports", "contracts", "conformance_reports", "ci_reports", "measurements"):
        referenced.extend(artifacts[group].values())
    referenced.extend([artifacts["baseline_receipt"], artifacts["ledger"]])

    missing = [rel for rel in referenced if not (REPO_ROOT / rel).is_file()]
    assert not missing, f"config references missing artifacts: {missing}"
    for rel in referenced:
        text = (REPO_ROOT / rel).read_text(encoding="utf-8", errors="replace")
        assert text.strip(), f"referenced artifact is empty: {rel}"

    # Phase reports and contracts required by the task contract.
    required_docs = [
        "experiments/PHASE0_REPORT.md",
        "experiments/PHASE0_BASELINE.md",
        "experiments/DEV_EVAL.md",
        "experiments/PARITY_SURFACE.md",
        "phase1/REPORT.md",
        "phase1/PROTOCOL.md",
        "phase2/REPORT.md",
        "phase2/PARITY_CONTRACT.md",
        "phase2/BRIDGE_PROTOCOL.md",
        "phase3/REPORT.md",
        "phase3/CODE_MODE_CONTRACT.md",
        "phase3/eval/EVAL_PLAN.md",
    ]
    for rel in required_docs:
        path = REPO_ROOT / rel
        assert path.is_file() and path.stat().st_size > 500, f"missing/too-small doc: {rel}"


def test_conformance_reports_match_config_expectations():
    config = load_json(CONFIG_PATH)

    oracle_report = load_json(REPO_ROOT / config["artifacts"]["conformance_reports"]["oracle"])
    assert oracle_report.get("summary", {}).get("passed", oracle_report.get("passed")) == 19 or (
        "SUMMARY total=19 passed=19 failed=0 skipped=0" in json.dumps(oracle_report)
    ), "unexpected oracle conformance report structure"

    phase2_report = load_json(REPO_ROOT / config["artifacts"]["conformance_reports"]["phase2"])
    p2 = phase2_report["summary"]
    expect2 = config["conformance"]["phase2"]
    assert p2["total"] == expect2["expected_total"] == 34
    assert p2["passed"] == expect2["expected_passed"] == 34
    assert p2["failed"] == expect2["expected_failed"] == 0
    assert p2.get("harness_errors", 0) == expect2["expected_harness_errors"] == 0

    phase3_report = load_json(REPO_ROOT / config["artifacts"]["conformance_reports"]["phase3"])
    p3 = phase3_report["totals"]
    expect3 = config["conformance"]["phase3"]
    assert p3["total"] == expect3["expected_total"] == 58
    assert p3["passed"] == expect3["expected_passed"] == 58
    assert p3["failed"] == expect3["expected_failed"] == 0
    assert p3["pending"] == expect3["expected_pending"] == 0
    assert p3["skipped"] == expect3["expected_skipped"] == 0

    phase1_report = load_json(REPO_ROOT / config["artifacts"]["conformance_reports"]["phase1"])
    p1 = phase1_report["summary"]
    expect1 = config["conformance"]["phase1"]
    assert p1["total"] == expect1["expected_total"]
    assert p1["passed"] == expect1["expected_passed"]
    assert p1["failed"] == expect1["expected_failed"]
    assert p1["skipped"] == expect1["expected_skipped"]


def test_toolchain_pin_files_and_manifests():
    config = load_json(CONFIG_PATH)

    pyproject = (REPO_ROOT / "pyproject.toml").read_text(encoding="utf-8")
    assert 'name = "ldlt-gkern"' in pyproject
    assert 'version = "0.1.0"' in pyproject
    assert 'requires-python = ">=3.11"' in pyproject
    assert 'pytest==9.1.1' in pyproject
    assert 'testpaths = ["tests", "experiments/tests"]' in pyproject

    lock = (REPO_ROOT / "uv.lock").read_text(encoding="utf-8")
    assert 'requires-python = ">=3.11"' in lock
    assert 'name = "ldlt-gkern"' in lock
    assert re.search(r'name = "pytest"\nversion = "9\.1\.1"', lock), "pytest not pinned in uv.lock"
    assert 'specifier = "==9.1.1"' in lock

    assert (REPO_ROOT / ".python-version").read_text(encoding="utf-8").strip() == config["runtimes"]["python"]["version"]
    assert (REPO_ROOT / ".nvmrc").read_text(encoding="utf-8").strip() == config["runtimes"]["node"]["version"]
    rust_toolchain = (REPO_ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")
    rust_version = config["runtimes"]["rust"]["version"]
    assert f'channel = "{rust_version}"' in rust_toolchain
    assert "rustfmt" in rust_toolchain and "clippy" in rust_toolchain

    # Existing component lockfiles and wasmtime pin.
    for lock_rel in (
        "phase1/host-rs/Cargo.lock",
        "phase1/adapters/rust_gitops/Cargo.lock",
        "phase2/core-rs/Cargo.lock",
        "phase3/host-rs/Cargo.lock",
    ):
        path = REPO_ROOT / lock_rel
        assert path.is_file() and path.stat().st_size > 100, f"missing Cargo.lock: {lock_rel}"

    phase1_cargo = (REPO_ROOT / "phase1" / "host-rs" / "Cargo.toml").read_text(encoding="utf-8")
    assert re.search(r'wasmtime\s*=\s*\{[^}]*version\s*=\s*"=27\.0\.0"', phase1_cargo), (
        "phase1 wasmtime pin =27.0.0 missing"
    )

    # Submodule revision pin must match actual checkout and stay clean.
    git = run_command(["git", "-C", "grounded-kernel", "rev-parse", "HEAD"], timeout=30)
    if git.returncode != 0:
        pytest.skip("git metadata unavailable for grounded-kernel submodule")
    assert git.stdout.strip() == config["project"]["oracle_revision"]
    assert git.stdout.strip() == config["workspace"]["oracle_revision"]
    assert git.stdout.strip() == config["security"]["submodule"]["expected_revision"]
    status = run_command(["git", "-C", "grounded-kernel", "status", "--porcelain"], timeout=30)
    status.assert_ok("grounded-kernel status")
    assert status.stdout.strip() == "", f"grounded-kernel is dirty:\n{status.stdout}"


def test_no_obvious_secrets_in_root_artifacts():
    candidates: list[Path] = []
    for rel in (
        "README.md",
        "pyproject.toml",
        "uv.lock",
        "Dockerfile",
        "Makefile",
        ".gitignore",
        ".python-version",
        "rust-toolchain.toml",
        ".nvmrc",
    ):
        path = REPO_ROOT / rel
        if path.is_file():
            candidates.append(path)
    for directory in ("config", ".github"):
        base = REPO_ROOT / directory
        if base.is_dir():
            candidates.extend(p for p in sorted(base.rglob("*")) if p.is_file())

    assert candidates, "no root artifacts found to scan"
    violations: list[str] = []
    for path in candidates:
        text = path.read_text(encoding="utf-8", errors="replace")
        for pattern in SECRET_PATTERNS:
            for match in pattern.finditer(text):
                violations.append(f"{path.relative_to(REPO_ROOT)}: {match.group(0)[:24]}...")
    assert not violations, "secret-like literals in root artifacts: " + "; ".join(violations)


def test_canonical_commands_in_makefile_and_config_consistent():
    config = load_json(CONFIG_PATH)
    makefile = (REPO_ROOT / "Makefile").read_text(encoding="utf-8")
    for phase in ("phase1", "phase2", "phase3"):
        command = config["phases"][phase]["command"]
        assert command in makefile, f"Makefile missing configured {phase} command: {command}"
    assert config["commands"]["test"] in makefile
    assert "pytest -v" in makefile
