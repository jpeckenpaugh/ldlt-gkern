"""Deferred-eval honesty, secret hygiene, and dev-eval hash pin checks."""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path

from conftest import REPO_ROOT, require_executable, run_command

EVAL_DIR = REPO_ROOT / "phase3" / "eval"
DEV_EVAL_TASKS = REPO_ROOT / "experiments" / "dev_eval" / "tasks.json"
DEV_EVAL_CONFIG = REPO_ROOT / "experiments" / "configs" / "phase0-dev-eval.json"
DEV_EVAL_SHA = REPO_ROOT / "experiments" / "configs" / "phase0-dev-eval.sha256"
SEALED_TASKS = REPO_ROOT / "grounded-kernel" / "data" / "sealed_tasks" / "tasks.json"
EXPECTED_SEALED_SHA256 = "0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003"
EXPECTED_TASK_SHA256 = "2a50109d59256c82f16565e565b591a83c2a8af3db694b8d4593c4b9c7a3a2a7"
EXPECTED_CONFIG_SHA256 = "deaf2a21129d4c8fa03dca5614b67794ef0c6f05942f87db94a92380dc9c4b0d"

SECRET_PATTERNS = [
    re.compile(r"sk-(?:proj-)?[A-Za-z0-9_-]{16,}"),
    re.compile(r"github_pat_[A-Za-z0-9_]{20,}"),
    re.compile(r"ghp_[A-Za-z0-9]{20,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"Bearer\s+[A-Za-z0-9._-]{12,}"),
]


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_phase3_eval_status_is_deferred_with_zero_model_calls(workspace_snapshot):
    require_executable("python3")
    last_run = EVAL_DIR / "last_run.json"
    workspace_snapshot([last_run])

    result = run_command(
        ["python3", str(EVAL_DIR / "eval_driver.py"), "--status"],
        cwd=REPO_ROOT,
        timeout=60,
        # Ensure no ambient endpoint variables mask the committed deferred state.
        env={
            "GKH_LLM_BASE_URL": "",
            "GKH_LLM_API_KEY": "",
            "GKH_LLM_MODEL": "",
        },
    )
    result.assert_ok("phase3 eval_driver --status")
    assert "DEFERRED_NO_ENDPOINT" in result.stdout, result.diagnostics()

    data = json.loads(last_run.read_text(encoding="utf-8"))
    assert data["eval_status"] == "DEFERRED_NO_ENDPOINT"
    assert data["model_calls_made"] == 0
    assert data["endpoint"]["configured"] is False
    assert data["endpoint"]["api_key_present"] is False
    assert data["endpoint"]["base_url"] == ""
    assert data.get("prompt_parity", {}).get("status") == "PASS"


def test_committed_configs_contain_no_llm_credentials_or_secrets():
    config_paths: list[Path] = []
    for base in (
        REPO_ROOT / "config",
        REPO_ROOT / "experiments" / "configs",
        REPO_ROOT / "phase3" / "eval" / "configs",
    ):
        if base.is_dir():
            config_paths.extend(
                p for p in sorted(base.rglob("*")) if p.is_file() and p.suffix in {".json", ".yaml", ".yml", ".toml", ".env"}
            )
    assert config_paths, "no committed config files found to audit"

    violations: list[str] = []
    for path in config_paths:
        text = path.read_text(encoding="utf-8", errors="replace")
        for pattern in SECRET_PATTERNS:
            if pattern.search(text):
                violations.append(f"{path.relative_to(REPO_ROOT)} matches {pattern.pattern}")
    assert not violations, "secret-like literals in committed configs: " + "; ".join(violations)

    deferred = json.loads(
        (EVAL_DIR / "configs" / "phase3-eval-deferred.json").read_text(encoding="utf-8")
    )
    # The deferred config documents why eval is deferred; it must not hold a
    # live endpoint or credential value.
    blob = json.dumps(deferred, sort_keys=True)
    assert "DEFERRED_NO_ENDPOINT" in blob
    assert "api_key" not in blob.lower() or "no " in blob.lower() or "false" in blob.lower()
    assert not re.search(r"https?://(?!127\.0\.0\.1|localhost)", blob), blob


def test_dev_eval_config_and_task_hashes_are_untouched():
    assert _sha256(DEV_EVAL_TASKS) == EXPECTED_TASK_SHA256
    assert _sha256(DEV_EVAL_CONFIG) == EXPECTED_CONFIG_SHA256

    pin_text = DEV_EVAL_SHA.read_text(encoding="utf-8")
    assert EXPECTED_TASK_SHA256 in pin_text
    assert EXPECTED_CONFIG_SHA256 in pin_text
    pinned_paths = set()
    for line in pin_text.splitlines():
        if line.strip():
            _digest, rel = line.split(None, 1)
            pinned_paths.add(rel.strip())
    assert pinned_paths == {
        "experiments/dev_eval/tasks.json",
        "experiments/configs/phase0-dev-eval.json",
    }

    config = json.loads(DEV_EVAL_CONFIG.read_text(encoding="utf-8"))
    assert config["eval_set"]["task_file_sha256"] == EXPECTED_TASK_SHA256
    assert config["model_baseline"]["baseline_scores"] is None
    assert config["model_baseline"]["status"] == "UNAVAILABLE"

    # Verify the sealed held-out file's digest without reading/using its content.
    assert SEALED_TASKS.is_file(), "grounded-kernel sealed tasks file missing"
    assert _sha256(SEALED_TASKS) == EXPECTED_SEALED_SHA256


def test_no_fabricated_phase3_ledger_row():
    ledger = (REPO_ROOT / "experiments" / "results.tsv").read_text(encoding="utf-8")
    for line in ledger.splitlines():
        columns = line.split("\t")
        assert "phase3" not in columns, f"fabricated phase3 result row: {line}"
