#!/usr/bin/env python3
"""Phase 2 differential parity harness (stdlib-only, system python3).

Runs each scenario through the Python oracle runner and the Rust core binary,
independently validates receipt seals per side (§8.1), normalizes (§8.2),
deep-compares normalized results, and writes JSON/Markdown reports.

Exit codes: 0 all pass; 1 divergence or seal failure; 2 harness/setup error.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
import normalizer  # noqa: E402
import schema_check  # noqa: E402

SCHEMA_DIR = REPO_ROOT / "phase2" / "schemas"
DEFAULT_SCENARIO_DIR = REPO_ROOT / "phase2" / "parity" / "scenarios"
DEFAULT_RUST_BIN = REPO_ROOT / "phase2" / "core-rs" / "target" / "debug" / "gkh-core-rs"
DEFAULT_ORACLE_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
ORACLE_RUNNER = SCRIPT_DIR / "oracle_runner.py"

# Both runners create a real temp root *inside* the per-side TMPDIR parent.
# Python uses tempfile.mkdtemp(prefix="gkh-phase2-") (8 random chars) and the
# Rust runner uses gkh-phase2-<8 chars>, so equal-length parent names mean the
# two raw temp roots (and every path derived from them) have identical lengths
# before normalization. Path length is observable through token_estimate and
# budget halving; don't paper over it in the normalizer.
SIDE_TMP_TAGS = {
    "oracle": "oracle-side",
    "rust": "rust-side--",
}


def side_tmp_dirs(run_root: Path, index: int, sid: str) -> Dict[str, Path]:
    """Create and return per-side TMPDIR parents with equal path lengths."""
    dirs = {
        side: run_root / f"{index:02d}-{sid}-{tag}"
        for side, tag in SIDE_TMP_TAGS.items()
    }
    if len(str(dirs["oracle"])) != len(str(dirs["rust"])):
        raise RuntimeError(
            "internal error: per-side TMPDIR parent names differ in length: "
            f"{dirs['oracle']} ({len(str(dirs['oracle']))}) vs "
            f"{dirs['rust']} ({len(str(dirs['rust']))})"
        )
    for directory in dirs.values():
        directory.mkdir(parents=True, exist_ok=True)
    return dirs


def _resolve_path_arg(raw: str, scenario_dir: Optional[Path] = None) -> Path:
    p = Path(raw)
    if p.is_absolute():
        return p
    candidates: List[Path] = []
    if scenario_dir is not None:
        candidates.append(scenario_dir / p)
        if not raw.endswith(".json"):
            candidates.append(scenario_dir / (raw + ".json"))
    candidates.append(Path.cwd() / p)
    candidates.append(REPO_ROOT / p)
    if not raw.endswith(".json"):
        candidates.append(REPO_ROOT / (raw + ".json"))
    for cand in candidates:
        if cand.is_file():
            return cand.resolve()
    # fall back to the most specific requested path for error reporting
    if p.exists():
        return p.resolve()
    return candidates[0]


def _resolve_executable(raw: str) -> str:
    if os.sep in raw or (os.altsep and os.altsep in raw):
        p = _resolve_path_arg(raw)
        return str(p)
    return raw


def _run_side(
    cmd: List[str],
    cwd: Path,
    env: Dict[str, str],
    timeout: float,
) -> Tuple[Optional[int], str, Optional[str]]:
    try:
        proc = subprocess.Popen(
            cmd,
            cwd=str(cwd),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            start_new_session=True,
        )
    except OSError as exc:
        return None, "", f"failed to spawn {cmd[0]!r}: {exc}"
    try:
        _stdout, stderr = proc.communicate(timeout=timeout)
        return proc.returncode, stderr, None
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            _stdout, stderr = proc.communicate(timeout=5)
        except Exception:
            stderr = ""
        return proc.returncode, stderr, f"timed out after {timeout}s"


def _stderr_tail(text: str, limit: int = 800) -> str:
    text = (text or "").strip()
    if len(text) <= limit:
        return text
    return "..." + text[-limit:]


def _harness_entry(
    sid: str,
    file_str: str,
    exit_codes: Dict[str, Optional[int]],
    error: str,
) -> dict:
    return {
        "id": sid,
        "file": file_str,
        "passed": False,
        "exit_codes": exit_codes,
        "seal_validation": {"checked_hashes": 0, "invalid": []},
        "ledger_diag": {"oracle": None, "rust": None},
        "divergences": [],
        "error": error,
    }


def run_one(
    scenario_path: Path,
    index: int,
    args: argparse.Namespace,
    run_root: Path,
    keep_tmp: bool,
) -> Tuple[dict, int]:
    """Run one scenario. Returns (report_entry, total_divergence_count)."""
    sid = scenario_path.stem
    try:
        file_str = str(scenario_path.resolve().relative_to(REPO_ROOT))
    except Exception:
        file_str = str(scenario_path)
    exit_codes: Dict[str, Optional[int]] = {"oracle": None, "rust": None}

    if not scenario_path.is_file():
        return _harness_entry(sid, file_str, exit_codes, f"scenario file not found: {scenario_path}"), 0
    try:
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return _harness_entry(sid, file_str, exit_codes, f"cannot read scenario JSON: {exc}"), 0
    if isinstance(scenario, dict) and isinstance(scenario.get("id"), str):
        sid = scenario["id"]
        try:
            file_str = str(scenario_path.resolve().relative_to(REPO_ROOT))
        except Exception:
            file_str = str(scenario_path)
    schema_errors = schema_check.validate(
        scenario, json.loads((SCHEMA_DIR / "scenario.schema.json").read_text(encoding="utf-8"))
    )
    if schema_errors:
        return (
            _harness_entry(
                sid,
                file_str,
                exit_codes,
                "invalid scenario schema: " + "; ".join(schema_errors[:8]),
            ),
            0,
        )

    side_dirs = side_tmp_dirs(run_root, index, sid)
    oracle_tmp = side_dirs["oracle"]
    rust_tmp = side_dirs["rust"]
    oracle_out = run_root / f"{index:02d}-{sid}-oracle-result.json"
    rust_out = run_root / f"{index:02d}-{sid}-rust-result.json"
    scenario_abs = str(scenario_path.resolve())

    base_env = dict(os.environ)
    if keep_tmp:
        base_env["GKH_PARITY_KEEP_TMP"] = "1"
    else:
        base_env.pop("GKH_PARITY_KEEP_TMP", None)

    oracle_env = dict(base_env)
    oracle_env["TMPDIR"] = str(oracle_tmp)
    rust_env = dict(base_env)
    rust_env["TMPDIR"] = str(rust_tmp)

    oracle_rc, oracle_err, oracle_failure = _run_side(
        [
            args.oracle_python,
            str(ORACLE_RUNNER),
            "--input",
            scenario_abs,
            "--output",
            str(oracle_out),
        ],
        REPO_ROOT,
        oracle_env,
        args.timeout,
    )
    rust_rc, rust_err, rust_failure = _run_side(
        [
            str(args.rust_bin),
            "run-scenario",
            "--input",
            scenario_abs,
            "--output",
            str(rust_out),
        ],
        REPO_ROOT,
        rust_env,
        args.timeout,
    )
    exit_codes = {"oracle": oracle_rc, "rust": rust_rc}

    problems: List[str] = []
    if oracle_failure:
        problems.append(f"oracle {oracle_failure}")
    if rust_failure:
        problems.append(f"rust {rust_failure}")
    if oracle_rc not in (None, 0):
        problems.append(
            f"oracle exited {oracle_rc}: {_stderr_tail(oracle_err)}"
        )
    if rust_rc not in (None, 0):
        problems.append(
            f"rust exited {rust_rc}: {_stderr_tail(rust_err)}"
        )
    if problems:
        return _harness_entry(sid, file_str, exit_codes, "; ".join(problems)), 0

    raw_sides: Dict[str, Any] = {}
    for side, out_path in (("oracle", oracle_out), ("rust", rust_out)):
        try:
            text = out_path.read_text(encoding="utf-8")
            raw_sides[side] = json.loads(text)
        except Exception as exc:
            return (
                _harness_entry(
                    sid,
                    file_str,
                    exit_codes,
                    f"unreadable {side} result {out_path}: {exc}",
                ),
                0,
            )
    result_schema = json.loads(
        (SCHEMA_DIR / "result.schema.json").read_text(encoding="utf-8")
    )
    for side in ("oracle", "rust"):
        res_errors = schema_check.validate(raw_sides[side], result_schema)
        if res_errors:
            return (
                _harness_entry(
                    sid,
                    file_str,
                    exit_codes,
                    f"invalid {side} result schema: " + "; ".join(res_errors[:8]),
                ),
                0,
            )

    oracle_seals = normalizer.validate_seals(raw_sides["oracle"], scenario)
    rust_seals = normalizer.validate_seals(raw_sides["rust"], scenario)
    invalid_entries: List[dict] = []
    for entry in oracle_seals["invalid"]:
        invalid_entries.append({"side": "oracle", **entry})
    for entry in rust_seals["invalid"]:
        invalid_entries.append({"side": "rust", **entry})
    seal_validation = {
        "checked_hashes": oracle_seals["checked_hashes"]
        + rust_seals["checked_hashes"],
        "invalid": invalid_entries,
    }

    ledger_diag = {
        "oracle": normalizer.ledger_diagnostics(raw_sides["oracle"]),
        "rust": normalizer.ledger_diagnostics(raw_sides["rust"]),
    }

    normalized_oracle = normalizer.normalize_result(raw_sides["oracle"], scenario)
    normalized_rust = normalizer.normalize_result(raw_sides["rust"], scenario)
    divergences, total_divergences = normalizer.compare_results(
        normalized_oracle, normalized_rust, limit=25
    )

    passed = (not invalid_entries) and total_divergences == 0
    entry = {
        "id": sid,
        "file": file_str,
        "passed": passed,
        "exit_codes": exit_codes,
        "seal_validation": seal_validation,
        "ledger_diag": ledger_diag,
        "divergences": divergences,
        "error": None,
    }
    return entry, total_divergences


def build_markdown(report: dict, divergence_totals: Dict[str, int]) -> str:
    lines: List[str] = []
    lines.append("# Phase 2 Parity Report")
    lines.append("")
    lines.append(f"- Schema: `{report['schema_version']}`")
    lines.append(f"- Generated: `{report['generated_at']}`")
    lines.append(f"- Oracle Python: `{report['oracle_python']}`")
    lines.append(f"- Rust binary: `{report['rust_bin']}`")
    s = report["summary"]
    lines.append(
        f"- Summary: total={s['total']} passed={s['passed']} "
        f"failed={s['failed']} harness_errors={s['harness_errors']}"
    )
    lines.append("")
    lines.append(
        "| Scenario | Status | Divergences | Seal invalid | Exit (oracle/rust) | First divergence path | Details |"
    )
    lines.append("| :--- | :--- | ---: | ---: | :--- | :--- | :--- |")
    for entry in report["scenarios"]:
        if entry["error"]:
            status = "HARNESS_ERROR"
        elif entry["passed"]:
            status = "PASS"
        else:
            status = "FAIL"
        total_div = divergence_totals.get(entry["id"], len(entry["divergences"]))
        div_text = str(total_div)
        if total_div > len(entry["divergences"]):
            div_text = f"{len(entry['divergences'])}+ (of {total_div})"
        first_path = ""
        if entry["divergences"]:
            first_path = str(entry["divergences"][0].get("path", ""))
            first_path = first_path.replace("|", "\\|")
        details_parts = []
        if entry["error"]:
            details_parts.append(str(entry["error"]).replace("|", "\\|").replace("\n", " "))
        if entry["seal_validation"]["invalid"]:
            details_parts.append(
                f"seal_invalid={len(entry['seal_validation']['invalid'])}"
            )
        ec = entry["exit_codes"]
        details = "; ".join(details_parts)
        lines.append(
            f"| {entry['id']} | {status} | {div_text} | "
            f"{len(entry['seal_validation']['invalid'])} | "
            f"{ec.get('oracle')}/{ec.get('rust')} | {first_path} | {details} |"
        )
    lines.append("")
    return "\n".join(lines) + "\n"


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Phase 2 differential parity harness")
    parser.add_argument("--scenario", action="append", default=[], help="scenario path or case id")
    parser.add_argument("--all", action="store_true", help="run all scenarios in scenario dir")
    parser.add_argument("--scenario-dir", default=str(DEFAULT_SCENARIO_DIR))
    parser.add_argument("--rust-bin", default=str(DEFAULT_RUST_BIN))
    parser.add_argument("--oracle-python", default=str(DEFAULT_ORACLE_PYTHON))
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--json-out", default=None)
    parser.add_argument("--md-out", default=None)
    parser.add_argument("--keep-tmp", action="store_true")
    ns = parser.parse_args(argv)

    scenario_dir = _resolve_path_arg(ns.scenario_dir)
    if not scenario_dir.is_dir():
        sys.stderr.write(f"run_parity: scenario dir not found: {scenario_dir}\n")
        return 2

    rust_bin = _resolve_executable(ns.rust_bin)
    oracle_python = (
        _resolve_executable(ns.oracle_python)
        if (os.sep in ns.oracle_python or (os.altsep and os.altsep in ns.oracle_python))
        else ns.oracle_python
    )
    ns.rust_bin = rust_bin
    ns.oracle_python = oracle_python

    selected: List[Path] = []
    if ns.all:
        selected.extend(sorted(scenario_dir.glob("*.json")))
    for raw in ns.scenario:
        selected.append(_resolve_path_arg(raw, scenario_dir))
    # de-duplicate while preserving order
    deduped: List[Path] = []
    seen = set()
    for p in selected:
        key = str(p)
        if key not in seen:
            seen.add(key)
            deduped.append(p)
    selected = deduped
    if not selected:
        sys.stderr.write("run_parity: no scenarios selected (use --all or --scenario)\n")
        return 2

    run_root = Path(tempfile.mkdtemp(prefix="gkh-parity-"))
    if ns.keep_tmp:
        print(f"run_parity: keeping temp dir {run_root}")
    entries: List[dict] = []
    divergence_totals: Dict[str, int] = {}
    try:
        for idx, scenario_path in enumerate(selected):
            try:
                entry, total_div = run_one(
                    scenario_path, idx, ns, run_root, ns.keep_tmp
                )
            except Exception as exc:
                sid = scenario_path.stem
                entry = _harness_entry(
                    sid,
                    str(scenario_path),
                    {"oracle": None, "rust": None},
                    f"harness exception: {type(exc).__name__}: {exc}",
                )
                total_div = 0
            divergence_totals[entry["id"]] = total_div
            entries.append(entry)
            if entry["error"]:
                print(f"HARNESS_ERROR {entry['id']} {entry['error']}")
            elif entry["passed"]:
                print(
                    f"PASS {entry['id']} exit=({entry['exit_codes']['oracle']},"
                    f"{entry['exit_codes']['rust']}) "
                    f"checked_hashes={entry['seal_validation']['checked_hashes']}"
                )
            else:
                print(
                    f"FAIL {entry['id']} divergences={total_div} "
                    f"seal_invalid={len(entry['seal_validation']['invalid'])} "
                    f"exit=({entry['exit_codes']['oracle']},{entry['exit_codes']['rust']}) "
                    f"first={entry['divergences'][0]['path'] if entry['divergences'] else '<none>'}"
                )
    finally:
        if not ns.keep_tmp:
            shutil.rmtree(run_root, ignore_errors=True)

    total = len(entries)
    passed = sum(1 for e in entries if e["passed"])
    harness_errors = sum(1 for e in entries if e["error"] is not None)
    failed = total - passed - harness_errors
    report = {
        "schema_version": "gkh-parity-report/1.0",
        "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(),
        "oracle_python": oracle_python,
        "rust_bin": rust_bin,
        "summary": {
            "total": total,
            "passed": passed,
            "failed": failed,
            "harness_errors": harness_errors,
        },
        "scenarios": entries,
    }
    if ns.json_out:
        out_path = Path(ns.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(
            json.dumps(report, ensure_ascii=True, indent=2) + "\n", encoding="utf-8"
        )
    if ns.md_out:
        md_path = Path(ns.md_out)
        md_path.parent.mkdir(parents=True, exist_ok=True)
        md_path.write_text(build_markdown(report, divergence_totals), encoding="utf-8")

    print(
        f"SUMMARY total={total} passed={passed} failed={failed} "
        f"harness_errors={harness_errors}"
    )
    if harness_errors > 0:
        return 2
    if failed > 0:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
