#!/usr/bin/env python3
"""Validate the Phase 0 development eval set, config, hashes, and seal.

Stdlib-only and compatible with Python 3.9+.
Exits non-zero and prints diagnostics on any validation failure.
"""

import hashlib
import json
import os
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
TASKS_PATH = REPO_ROOT / "experiments/dev_eval/tasks.json"
CONFIG_PATH = REPO_ROOT / "experiments/configs/phase0-dev-eval.json"
HASH_PATH = REPO_ROOT / "experiments/configs/phase0-dev-eval.sha256"
SEALED_PATH = REPO_ROOT / "grounded-kernel/data/sealed_tasks/tasks.json"

EXPECTED_SEALED_SHA256 = "0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003"

ALLOWED_CATEGORIES = {
    "grounded_repo_lookup",
    "grounded_code_edit",
    "js_ts_code_edit",
    "negative_probe",
    "gcot_behavior_probe",
}

SECRET_PATTERNS = [
    re.compile(r"sk-[A-Za-z0-9_-]{16,}"),
    re.compile(r"ghp_[A-Za-z0-9]{20,}"),
    re.compile(r"xox[baprs]-[A-Za-z0-9-]{10,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"Bearer\s+[A-Za-z0-9._-]{12,}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
]

FORBIDDEN_META_RE = re.compile(
    r"(sealed_tasks|grounded-kernel/data/sealed|/data/sealed|held[_-]?out)",
    re.IGNORECASE,
)

SENSITIVE_KEY_NAMES = {
    "api_key",
    "apikey",
    "secret",
    "password",
    "access_token",
    "auth_token",
    "authorization",
}

REQUIRED_TASK_FIELDS = [
    "id",
    "category",
    "source",
    "task_statement",
    "requires_llm",
    "llm_requirement",
    "tags",
    "input",
    "verification",
]

REQUIRED_VERIFICATION_FIELDS = [
    "method",
    "mechanically_checkable",
    "expected",
    "pass_criteria",
    "fail_criteria",
]

REQUIRED_METRICS = [
    "success",
    "wrong_claim",
    "tokens",
    "wall_time_seconds",
    "cost_usd",
    "turns",
    "terminal_diagnostics",
]


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def canonical_json_text(obj):
    return json.dumps(obj, sort_keys=True, indent=2, ensure_ascii=False) + "\n"


def load_json(path):
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def parse_hash_file(path):
    entries = []
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 2 or not re.fullmatch(r"[0-9a-f]{64}", parts[0]):
            raise ValueError("malformed sha256 line {}: {!r}".format(lineno, raw))
        entries.append((parts[0], parts[1]))
    return entries


def scan_secrets_in_text(text, known_secret_values, errors, label):
    for pattern in SECRET_PATTERNS:
        if pattern.search(text):
            errors.append("{}: matched forbidden credential pattern {}".format(label, pattern.pattern))
    for value in known_secret_values:
        if value and value in text:
            errors.append("{}: contains value from a sensitive environment variable".format(label))


def scan_sensitive_keys(obj, path, errors):
    if isinstance(obj, dict):
        for key, value in obj.items():
            key_l = str(key).lower()
            sensitive = key_l in SENSITIVE_KEY_NAMES or key_l.endswith(
                ("_api_key", "_secret", "_password", "_access_token")
            )
            if sensitive and isinstance(value, str) and value.strip():
                if value.strip().lower() not in ("none", "null", "<redacted>"):
                    errors.append("suspicious secret-like config key {}.{} has a literal value".format(path, key))
            scan_sensitive_keys(value, "{}.{}".format(path, key), errors)
    elif isinstance(obj, list):
        for idx, item in enumerate(obj):
            scan_sensitive_keys(item, "{}[{}]".format(path, idx), errors)


def validate():
    errors = []
    checks = []

    for label, path in [
        ("tasks file", TASKS_PATH),
        ("config file", CONFIG_PATH),
        ("hash file", HASH_PATH),
        ("sealed task file", SEALED_PATH),
    ]:
        if not path.is_file():
            errors.append("missing {}: {}".format(label, path))
    if errors:
        return checks, errors

    tasks_text = TASKS_PATH.read_text(encoding="utf-8")
    config_text = CONFIG_PATH.read_text(encoding="utf-8")
    try:
        tasks_doc = json.loads(tasks_text)
        config = json.loads(config_text)
    except json.JSONDecodeError as exc:
        errors.append("invalid JSON: {}".format(exc))
        return checks, errors

    # Canonical JSON formatting (sorted keys, 2-space indent, trailing newline).
    if tasks_text != canonical_json_text(tasks_doc):
        errors.append("tasks.json is not in canonical sorted-key indent=2 form")
    else:
        checks.append("tasks.json canonical JSON formatting")
    if config_text != canonical_json_text(config):
        errors.append("config JSON is not in canonical sorted-key indent=2 form")
    else:
        checks.append("config canonical JSON formatting")

    # Tasks document structure.
    for field in ["schema_version", "task_set_id", "task_set_version", "split", "tasks"]:
        if field not in tasks_doc:
            errors.append("tasks.json missing top-level field: {}".format(field))
    if tasks_doc.get("split") != "development":
        errors.append("tasks.json split must be 'development'")
    tasks = tasks_doc.get("tasks")
    if not isinstance(tasks, list) or not tasks:
        errors.append("tasks.json tasks must be a non-empty list")
        return checks, errors

    if len(tasks) < 10 or len(tasks) > 15:
        errors.append("task count {} outside requested 10-15 range".format(len(tasks)))
    else:
        checks.append("task count in 10-15 range: {}".format(len(tasks)))

    ids = set()
    category_counts = {}
    method_counts = {}
    for idx, task in enumerate(tasks):
        if not isinstance(task, dict):
            errors.append("task[{}] is not an object".format(idx))
            continue
        tid = task.get("id", "<missing-id>")
        for field in REQUIRED_TASK_FIELDS:
            if field not in task:
                errors.append("task {} missing required field: {}".format(tid, field))
        if not isinstance(tid, str) or not tid:
            errors.append("task[{}] has invalid id".format(idx))
        elif tid in ids:
            errors.append("duplicate task id: {}".format(tid))
        else:
            ids.add(tid)

        category = task.get("category")
        if category not in ALLOWED_CATEGORIES:
            errors.append("task {} has unexpected category: {!r}".format(tid, category))
        else:
            category_counts[category] = category_counts.get(category, 0) + 1

        if not isinstance(task.get("requires_llm"), bool):
            errors.append("task {} requires_llm must be boolean".format(tid))
        if not isinstance(task.get("tags"), list) or not all(isinstance(x, str) for x in task.get("tags", [])):
            errors.append("task {} tags must be list[str]".format(tid))

        source = task.get("source")
        if not isinstance(source, dict) or not source.get("kind") or not source.get("reference"):
            errors.append("task {} source must contain non-empty kind and reference".format(tid))

        # Metadata scan for sealed/held-out references (never reads held-out content).
        meta_blobs = [
            str(task.get("id", "")),
            str(task.get("category", "")),
            " ".join(str(x) for x in task.get("tags", []) if isinstance(x, str)),
        ]
        if isinstance(source, dict):
            meta_blobs.extend([str(source.get("kind", "")), str(source.get("reference", ""))])
        for blob in meta_blobs:
            if FORBIDDEN_META_RE.search(blob):
                errors.append("task {} metadata references sealed/held-out source: {!r}".format(tid, blob))

        inp = task.get("input")
        if not isinstance(inp, dict) or not isinstance(inp.get("fixtures", {}), dict):
            errors.append("task {} input must contain fixtures dict".format(tid))
        else:
            for rel in inp.get("fixtures", {}):
                p = Path(rel)
                if p.is_absolute() or ".." in p.parts:
                    errors.append("task {} fixture path escapes workspace: {}".format(tid, rel))
                spec = inp["fixtures"][rel]
                if not isinstance(spec, dict) or not isinstance(spec.get("content"), str) or not spec["content"].strip():
                    errors.append("task {} fixture {} must have non-empty content".format(tid, rel))

        ver = task.get("verification")
        if not isinstance(ver, dict):
            errors.append("task {} verification must be object".format(tid))
        else:
            for field in REQUIRED_VERIFICATION_FIELDS:
                if field not in ver:
                    errors.append("task {} verification missing field: {}".format(tid, field))
            if ver.get("mechanically_checkable") is not True:
                errors.append("task {} verification.mechanically_checkable must be true".format(tid))
            method = ver.get("method")
            if isinstance(method, str):
                method_counts[method] = method_counts.get(method, 0) + 1
            if method == "temp_workspace_command" and not ver.get("command"):
                errors.append("task {} temp_workspace_command verification needs command".format(tid))
            if method == "string_match_case_insensitive" and not isinstance(ver.get("expected"), str):
                errors.append("task {} string_match expected must be string".format(tid))
            if method == "abstention_exact" and str(ver.get("expected", "")).upper() != "UNKNOWN":
                errors.append("task {} abstention_exact expected must be UNKNOWN".format(tid))

    # Config required fields and counts.
    for field in ["config_id", "eval_set", "held_out_policy", "model_baseline", "metrics_schema"]:
        if field not in config:
            errors.append("config missing required field: {}".format(field))
    eval_set = config.get("eval_set", {})
    if eval_set.get("split") != "development":
        errors.append("config eval_set.split must be 'development'")
    if eval_set.get("id") != tasks_doc.get("task_set_id"):
        errors.append("config eval_set.id does not match tasks task_set_id")
    if eval_set.get("version") != tasks_doc.get("task_set_version"):
        errors.append("config eval_set.version does not match tasks task_set_version")
    if eval_set.get("task_count") != len(tasks):
        errors.append("config eval_set.task_count {} != actual {}".format(eval_set.get("task_count"), len(tasks)))
    if eval_set.get("categories") != dict(sorted(category_counts.items())):
        errors.append("config eval_set.categories does not match computed categories")
    if eval_set.get("verification_methods") != dict(sorted(method_counts.items())):
        errors.append("config eval_set.verification_methods does not match computed methods")
    class_counts = eval_set.get("classification_counts", {})
    expected_class = {
        "mechanically_checkable": sum(1 for t in tasks if t.get("verification", {}).get("mechanically_checkable") is True),
        "llm_required": sum(1 for t in tasks if t.get("requires_llm") is True),
        "negative_probes": sum(1 for t in tasks if t.get("category") == "negative_probe"),
        "js_ts_relevant": sum(1 for t in tasks if "js-ts" in t.get("tags", []) or t.get("category") == "js_ts_code_edit"),
        "gcot_behavior_probes": sum(1 for t in tasks if t.get("category") == "gcot_behavior_probe"),
    }
    if class_counts != expected_class:
        errors.append("config eval_set.classification_counts mismatch: {} != {}".format(class_counts, expected_class))

    # Metrics schema coverage.
    field_defs = config.get("metrics_schema", {}).get("per_task_record", {}).get("field_definitions", {})
    metric_errors = []
    for metric in REQUIRED_METRICS:
        if metric not in field_defs:
            metric_errors.append("metrics_schema missing required metric definition: {}".format(metric))
    errors.extend(metric_errors)
    if not metric_errors:
        checks.append("metrics schema covers success, wrong_claim, tokens, wall_time, cost, turns, terminal_diagnostics")

    # Hash checks: tasks <-> config and .sha256 file for both files.
    tasks_sha = sha256_file(TASKS_PATH)
    config_sha = sha256_file(CONFIG_PATH)
    if eval_set.get("task_file") != "experiments/dev_eval/tasks.json":
        errors.append("config eval_set.task_file has unexpected path")
    if eval_set.get("task_file_sha256") != tasks_sha:
        errors.append("config task_file_sha256 does not match tasks.json ({})".format(tasks_sha))
    else:
        checks.append("config task_file_sha256 matches tasks.json")

    try:
        entries = parse_hash_file(HASH_PATH)
        seen = {}
        for expected_hash, rel in entries:
            target = REPO_ROOT / rel
            if not target.is_file():
                errors.append(".sha256 references missing file: {}".format(rel))
                continue
            actual = sha256_file(target)
            seen[rel] = expected_hash
            if actual != expected_hash:
                errors.append(".sha256 mismatch for {}: expected {}, actual {}".format(rel, expected_hash, actual))
        required_hash_entries = {
            "experiments/dev_eval/tasks.json",
            "experiments/configs/phase0-dev-eval.json",
        }
        if set(seen) != required_hash_entries:
            errors.append(
                ".sha256 must list exactly tasks.json and config, found {}".format(sorted(seen))
            )
        if seen.get("experiments/dev_eval/tasks.json") == tasks_sha:
            checks.append(".sha256 task hash matches")
        if seen.get("experiments/configs/phase0-dev-eval.json") == config_sha:
            checks.append(".sha256 config hash matches")
    except ValueError as exc:
        errors.append(str(exc))

    # Sealed hash check only; never parse or inspect sealed contents.
    sealed_sha = sha256_file(SEALED_PATH)
    if sealed_sha != EXPECTED_SEALED_SHA256:
        errors.append("sealed tasks hash mismatch: expected {}, actual {}".format(EXPECTED_SEALED_SHA256, sealed_sha))
    else:
        checks.append("sealed hash matches expected {}".format(sealed_sha))
    hp = config.get("held_out_policy", {})
    if hp.get("expected_sealed_sha256") != EXPECTED_SEALED_SHA256:
        errors.append("config expected_sealed_sha256 mismatch")
    if hp.get("verified_sealed_sha256") != sealed_sha:
        errors.append("config verified_sealed_sha256 does not match actual sealed hash")
    if hp.get("sealed_hash_matches") is not True:
        errors.append("config held_out_policy.sealed_hash_matches must be true")
    if hp.get("split") != "development" or hp.get("sealed_held_out_excluded") is not True:
        errors.append("config held_out_policy must mark development split and sealed exclusion")

    # Model baseline honesty checks.
    mb = config.get("model_baseline", {})
    if mb.get("status") not in ("AVAILABLE", "UNAVAILABLE"):
        errors.append("model_baseline.status must be AVAILABLE or UNAVAILABLE")
    if mb.get("status") == "UNAVAILABLE" and (not mb.get("reason") or mb.get("baseline_scores") is not None):
        errors.append("UNAVAILABLE model baseline must give reason and null baseline_scores")
    if mb.get("status") == "AVAILABLE" and mb.get("baseline_scores") is None:
        errors.append("AVAILABLE model baseline must include baseline_scores")

    # Secret scans (config and tasks).
    known_secret_values = []
    for key, value in os.environ.items():
        upper = key.upper()
        if any(marker in upper for marker in ("API_KEY", "SECRET", "TOKEN", "PASSWORD")) and len(value) >= 8:
            known_secret_values.append(value)
    scan_secrets_in_text(config_text, known_secret_values, errors, "config")
    scan_secrets_in_text(tasks_text, known_secret_values, errors, "tasks")
    scan_sensitive_keys(config, "config", errors)
    scan_sensitive_keys(tasks_doc, "tasks", errors)
    if not any("secret" in e or "credential" in e or "sensitive" in e for e in errors):
        checks.append("no obvious secret values found in config/tasks")

    checks.append("unique task IDs: {}".format(len(ids)))
    checks.append("categories: {}".format(dict(sorted(category_counts.items()))))
    return checks, errors


def main():
    checks, errors = validate()
    print("Phase 0 dev eval validation")
    print("===========================")
    for check in checks:
        print("OK   - {}".format(check))
    if errors:
        print("\nFAILED with {} error(s):".format(len(errors)))
        for err in errors:
            print("FAIL - {}".format(err))
        print("\nRESULT: FAIL")
        return 1
    print("\nRESULT: PASS ({} checks)".format(len(checks)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
