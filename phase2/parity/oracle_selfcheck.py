#!/usr/bin/env python3
"""Oracle self-check: run every scenario through oracle_runner.py, validate
scenario/result schemas and receipt seals, and write a factual report.

Runs under system python3 (stdlib-only); spawns the oracle venv Python.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
import normalizer  # noqa: E402
import schema_check  # noqa: E402

SCHEMA_DIR = REPO_ROOT / "phase2" / "schemas"
ORACLE_RUNNER = SCRIPT_DIR / "oracle_runner.py"
DEFAULT_ORACLE_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
DEFAULT_SCENARIO_DIR = SCRIPT_DIR / "scenarios"


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


PLACEHOLDERS = (
    "<TMP>",
    "<TIMESTAMP>",
    "<DURATION>",
    "<SHA256>",
    "<ENTRY_HASH>",
    "<OS_ERROR>",
    "<JSON_ERROR>",
    "<EPOCH_MS>",
)


def count_diff_points(node: Any) -> int:
    if isinstance(node, dict):
        return sum(count_diff_points(v) for v in node.values())
    if isinstance(node, list):
        return sum(count_diff_points(v) for v in node)
    return 1


def count_placeholders(obj: Any, counts: Dict[str, int]) -> None:
    if isinstance(obj, str):
        for ph in PLACEHOLDERS:
            c = obj.count(ph)
            if c:
                counts[ph] = counts.get(ph, 0) + c
    elif isinstance(obj, list):
        for v in obj:
            count_placeholders(v, counts)
    elif isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(k, str):
                for ph in PLACEHOLDERS:
                    c = k.count(ph)
                    if c:
                        counts[ph] = counts.get(ph, 0) + c
            count_placeholders(v, counts)


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Oracle runner self-check")
    parser.add_argument("--scenario-dir", default=str(DEFAULT_SCENARIO_DIR))
    parser.add_argument("--oracle-python", default=str(DEFAULT_ORACLE_PYTHON))
    parser.add_argument("--out", default=str(SCRIPT_DIR / "reports" / "oracle_selfcheck.json"))
    ns = parser.parse_args(argv)

    scenario_dir = Path(ns.scenario_dir)
    scenario_schema = json.loads(
        (SCHEMA_DIR / "scenario.schema.json").read_text(encoding="utf-8")
    )
    result_schema = json.loads(
        (SCHEMA_DIR / "result.schema.json").read_text(encoding="utf-8")
    )
    files = sorted(scenario_dir.glob("*.json"))
    entries = []
    tmpdir = tempfile.mkdtemp(prefix="gkh-oracle-selfcheck-")
    passed = 0
    failed = 0
    try:
        for path in files:
            entry: Dict[str, Any] = {
                "id": path.stem,
                "file": str(path.relative_to(REPO_ROOT))
                if path.is_relative_to(REPO_ROOT)
                else str(path),
                "exit_code": None,
                "scenario_schema_valid": False,
                "result_schema_valid": False,
                "operations": 0,
                "operation_errors": 0,
                "seal_validation": {"checked_hashes": 0, "invalid": []},
                "ledger_diag": None,
                "normalized_sha256": None,
                "normalized_bytes": None,
                "diff_points": None,
                "normalized_placeholders": {},
                "error": None,
            }
            try:
                scenario = json.loads(path.read_text(encoding="utf-8"))
                sc_errors = schema_check.validate(scenario, scenario_schema)
                entry["scenario_schema_valid"] = not sc_errors
                if sc_errors:
                    entry["error"] = "scenario schema: " + "; ".join(sc_errors[:5])
                else:
                    out_path = Path(tmpdir) / f"{path.stem}.json"
                    proc = subprocess.run(
                        [
                            ns.oracle_python,
                            str(ORACLE_RUNNER),
                            "--input",
                            str(path.resolve()),
                            "--output",
                            str(out_path),
                        ],
                        capture_output=True,
                        text=True,
                        cwd=str(REPO_ROOT),
                    )
                    entry["exit_code"] = proc.returncode
                    if proc.returncode != 0:
                        entry["error"] = (
                            f"oracle_runner exited {proc.returncode}: "
                            + proc.stderr.strip()[-500:]
                        )
                    else:
                        raw = json.loads(out_path.read_text(encoding="utf-8"))
                        res_errors = schema_check.validate(raw, result_schema)
                        entry["result_schema_valid"] = not res_errors
                        entry["operations"] = len(raw.get("operations", []))
                        entry["operation_errors"] = sum(
                            1
                            for op in raw.get("operations", [])
                            if isinstance(op, dict) and op.get("status") == "error"
                        )
                        seals = normalizer.validate_seals(raw, scenario)
                        entry["seal_validation"] = seals
                        entry["ledger_diag"] = normalizer.ledger_diagnostics(raw)
                        normalized = normalizer.normalize_result(raw, scenario)
                        canonical_norm = normalizer.canonical_json(normalized)
                        entry["normalized_sha256"] = sha256_text(canonical_norm)
                        entry["normalized_bytes"] = len(canonical_norm.encode("utf-8"))
                        entry["diff_points"] = count_diff_points(normalized)
                        placeholders: Dict[str, int] = {}
                        count_placeholders(normalized, placeholders)
                        entry["normalized_placeholders"] = placeholders
                        if res_errors:
                            entry["error"] = (
                                "result schema: " + "; ".join(res_errors[:5])
                            )
                        elif seals["invalid"]:
                            entry["error"] = "seal validation failed"
            except Exception as exc:
                entry["error"] = f"{type(exc).__name__}: {exc}"
            ok = (
                entry["exit_code"] == 0
                and entry["scenario_schema_valid"]
                and entry["result_schema_valid"]
                and not entry["seal_validation"]["invalid"]
                and entry["error"] is None
            )
            entry["passed"] = ok
            if ok:
                passed += 1
            else:
                failed += 1
            entries.append(entry)
            status = "PASS" if ok else "FAIL"
            print(
                f"{status} {entry['id']} exit={entry['exit_code']} "
                f"ops={entry['operations']} op_errors={entry['operation_errors']} "
                f"seals={entry['seal_validation']['checked_hashes']} "
                f"seal_invalid={len(entry['seal_validation']['invalid'])}"
            )
    finally:
        import shutil

        shutil.rmtree(tmpdir, ignore_errors=True)

    report = {
        "schema_version": "gkh-oracle-selfcheck/1.0",
        "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(),
        "oracle_python": ns.oracle_python,
        "oracle_runner": str(ORACLE_RUNNER),
        "scenario_dir": str(scenario_dir),
        "summary": {
            "total": len(entries),
            "passed": passed,
            "failed": failed,
        },
        "scenarios": entries,
    }
    out_path = Path(ns.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(
        json.dumps(report, ensure_ascii=True, indent=2) + "\n", encoding="utf-8"
    )
    print(f"SUMMARY total={len(entries)} passed={passed} failed={failed}")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
