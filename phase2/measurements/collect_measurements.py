#!/usr/bin/env python3
"""Collect Phase 2 measurements and complexity metrics (stdlib only).

Measures what is actually available on this host (no fabricated numbers):
  * environment (OS/kernel, rustc/cargo, Python, SQLite, git, arch, CPU)
  * oracle submodule HEAD/status and conformance 19/19 before/after
  * startup (gkh-core-rs --version, empty scenario both sides) when binary exists
  * peak RSS for full_vertical_slice_mixed on both sides when binary exists
  * sidecar measurements (from phase2/bridge/eval_measurements.json if present,
    plus Rust cold/warm plugin scenario wall time when binary exists)
  * token-economy estimates computed from real oracle outputs
  * parity counts from phase2/parity/reports/oracle_selfcheck.json
  * per-module migration complexity (LOC, public API, unsafe/FFI, tests)
  * remaining-work/risk estimates grounded in the oracle source tree

Writes:
  phase2/measurements/measurements.json
  phase2/measurements/phase2-metrics.json   (same data, README §7 name)
  phase2/measurements/MEASUREMENTS.md
  phase2/measurements/COMPLEXITY.md
  phase2/measurements/oracle_receipt.json
"""

from __future__ import annotations

import argparse
import ast
import datetime as _dt
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
PHASE2_DIR = REPO_ROOT / "phase2"
CORE_RS = PHASE2_DIR / "core-rs"
PARITY_DIR = PHASE2_DIR / "parity"
MEASUREMENTS_DIR = PHASE2_DIR / "measurements"
ORACLE_SRC = REPO_ROOT / "grounded-kernel" / "src" / "grounded_kernel"
ORACLE_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
ORACLE_RUNNER = PARITY_DIR / "oracle_runner.py"
EXPECTED_HEAD = "d147e8fc9b4e7b81fe915636bb87f88753635bd8"
RUST_BIN = CORE_RS / "target" / "debug" / "gkh-core-rs"

# Add parity + core-rs scripts to path for stdlib helpers we own.
for extra in (str(PARITY_DIR), str(CORE_RS / "scripts")):
    if extra not in sys.path:
        sys.path.insert(0, extra)
import normalizer  # noqa: E402
import audit_unsafe  # noqa: E402


def run_cmd(
    cmd: List[str],
    cwd: Optional[Path] = None,
    timeout: float = 120.0,
    env: Optional[Dict[str, str]] = None,
) -> Dict[str, Any]:
    t0 = time.perf_counter()
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd) if cwd else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=timeout,
            env=env,
        )
        elapsed = (time.perf_counter() - t0) * 1000.0
        return {
            "command": cmd,
            "cwd": str(cwd) if cwd else None,
            "exit_code": proc.returncode,
            "elapsed_ms": elapsed,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
            "error": None,
        }
    except subprocess.TimeoutExpired:
        elapsed = (time.perf_counter() - t0) * 1000.0
        return {
            "command": cmd,
            "cwd": str(cwd) if cwd else None,
            "exit_code": None,
            "elapsed_ms": elapsed,
            "stdout": "",
            "stderr": "",
            "error": f"timed out after {timeout}s",
        }
    except OSError as exc:
        elapsed = (time.perf_counter() - t0) * 1000.0
        return {
            "command": cmd,
            "cwd": str(cwd) if cwd else None,
            "exit_code": None,
            "elapsed_ms": elapsed,
            "stdout": "",
            "stderr": "",
            "error": f"{type(exc).__name__}: {exc}",
        }


def stats_ms(runs_ms: List[float]) -> Dict[str, Any]:
    if not runs_ms:
        return {"runs_ms": [], "median_ms": None, "min_ms": None, "max_ms": None}
    return {
        "runs_ms": [round(v, 3) for v in runs_ms],
        "median_ms": round(statistics.median(runs_ms), 3),
        "min_ms": round(min(runs_ms), 3),
        "max_ms": round(max(runs_ms), 3),
    }


def measure_environment() -> Dict[str, Any]:
    uname = os.uname()
    cpu = platform.processor() or ""
    if sys.platform == "darwin":
        c = run_cmd(["sysctl", "-n", "machdep.cpu.brand_string"], timeout=10)
        if c["exit_code"] == 0 and c["stdout"].strip():
            cpu = c["stdout"].strip()
    elif Path("/proc/cpuinfo").is_file():
        for line in Path("/proc/cpuinfo").read_text(errors="replace").splitlines():
            if line.lower().startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    rustc = run_cmd(["rustc", "--version"], timeout=30)
    cargo = run_cmd(["cargo", "--version"], timeout=30)
    git = run_cmd(["git", "--version"], timeout=30)
    py_sys = run_cmd([sys.executable, "--version"], timeout=30)
    py_oracle = run_cmd([str(ORACLE_PYTHON), "--version"], timeout=30)
    sqlite_oracle = run_cmd(
        [str(ORACLE_PYTHON), "-c", "import sqlite3; print(sqlite3.sqlite_version)"],
        timeout=30,
    )
    sqlite_sys = run_cmd(
        [sys.executable, "-c", "import sqlite3; print(sqlite3.sqlite_version)"],
        timeout=30,
    )
    return {
        "os": platform.platform(),
        "system": uname.sysname,
        "kernel_release": uname.release,
        "arch": uname.machine,
        "cpu_model": cpu,
        "rustc": rustc["stdout"].strip() if rustc["exit_code"] == 0 else None,
        "cargo": cargo["stdout"].strip() if cargo["exit_code"] == 0 else None,
        "git": git["stdout"].strip() if git["exit_code"] == 0 else None,
        "python_system": py_sys["stdout"].strip() if py_sys["exit_code"] == 0 else sys.version.split()[0],
        "python_oracle": py_oracle["stdout"].strip() if py_oracle["exit_code"] == 0 else None,
        "python_oracle_executable": str(ORACLE_PYTHON),
        "sqlite_version_oracle": sqlite_oracle["stdout"].strip() if sqlite_oracle["exit_code"] == 0 else None,
        "sqlite_version_system_python": sqlite_sys["stdout"].strip() if sqlite_sys["exit_code"] == 0 else None,
    }


def submodule_state() -> Dict[str, Any]:
    head = run_cmd(["git", "-C", str(REPO_ROOT / "grounded-kernel"), "rev-parse", "HEAD"], timeout=30)
    status = run_cmd(["git", "-C", str(REPO_ROOT / "grounded-kernel"), "status", "--porcelain"], timeout=30)
    head_str = head["stdout"].strip() if head["exit_code"] == 0 else None
    status_str = status["stdout"] if status["exit_code"] == 0 else None
    return {
        "head": head_str,
        "head_matches_expected": head_str == EXPECTED_HEAD,
        "status_porcelain": status_str,
        "clean": status["exit_code"] == 0 and status_str == "",
    }


def run_conformance() -> Dict[str, Any]:
    res = run_cmd(
        [str(ORACLE_PYTHON), str(REPO_ROOT / "experiments" / "conformance" / "runner.py")],
        cwd=REPO_ROOT,
        timeout=180,
    )
    summary = None
    for line in res["stdout"].splitlines():
        if line.startswith("SUMMARY "):
            summary = line.strip()
    passed_19 = summary == "SUMMARY total=19 passed=19 failed=0 skipped=0"
    return {
        "command": [str(ORACLE_PYTHON), "experiments/conformance/runner.py"],
        "exit_code": res["exit_code"],
        "summary_line": summary,
        "passed_19_of_19": passed_19 and res["exit_code"] == 0,
        "stdout": res["stdout"],
        "stderr": res["stderr"],
        "elapsed_ms": round(res["elapsed_ms"], 3),
    }


def measure_startup(tmpdir: Path, env_base: Dict[str, str]) -> Dict[str, Any]:
    binary_present = RUST_BIN.is_file() and os.access(str(RUST_BIN), os.X_OK)
    empty_scenario = {
        "schema_version": "gkh-scenario/1.0",
        "id": "measurement_empty_status",
        "description": "startup measurement: single verb_status",
        "session": {},
        "fixture": {},
        "operations": [{"op": "verb_status"}],
    }
    scenario_path = tmpdir / "empty_status.json"
    scenario_path.write_text(json.dumps(empty_scenario, indent=2) + "\n", encoding="utf-8")
    baseline_runs = []
    for _ in range(5):
        r = run_cmd(["/usr/bin/true"], timeout=30, env=env_base)
        baseline_runs.append(r["elapsed_ms"])
    python_baseline_runs = []
    for _ in range(5):
        r = run_cmd([str(ORACLE_PYTHON), "-c", "pass"], timeout=30, env=env_base)
        python_baseline_runs.append(r["elapsed_ms"])
    oracle_runs = []
    for index in range(5):
        out = tmpdir / f"empty_oracle_{index}.json"
        r = run_cmd(
            [
                str(ORACLE_PYTHON),
                str(ORACLE_RUNNER),
                "--input",
                str(scenario_path),
                "--output",
                str(out),
            ],
            cwd=REPO_ROOT,
            timeout=120,
            env=env_base,
        )
        if r["exit_code"] != 0:
            oracle_runs = []
            break
        oracle_runs.append(r["elapsed_ms"])
    rust_runs: List[float] = []
    version_runs: List[float] = []
    if binary_present:
        for _ in range(5):
            r = run_cmd([str(RUST_BIN), "--version"], timeout=30, env=env_base)
            if r["exit_code"] == 0:
                version_runs.append(r["elapsed_ms"])
        for index in range(5):
            out = tmpdir / f"empty_rust_{index}.json"
            r = run_cmd(
                [
                    str(RUST_BIN),
                    "run-scenario",
                    "--input",
                    str(scenario_path),
                    "--output",
                    str(out),
                ],
                cwd=REPO_ROOT,
                timeout=120,
                env=env_base,
            )
            if r["exit_code"] != 0:
                rust_runs = []
                break
            rust_runs.append(r["elapsed_ms"])
    result: Dict[str, Any] = {
        "binary": str(RUST_BIN),
        "binary_present": binary_present,
        "empty_scenario": str(scenario_path.name),
        "spawn_baseline_true_ms": stats_ms(baseline_runs),
        "spawn_baseline_oracle_python_ms": stats_ms(python_baseline_runs),
        "oracle": stats_ms(oracle_runs) if oracle_runs else {"status": "error"},
        "rust": stats_ms(rust_runs) if rust_runs else (
            {"status": "pending", "reason": "Rust binary not built/present at measurement time"}
        ),
        "rust_version_startup": stats_ms(version_runs) if version_runs else (
            {"status": "pending", "reason": "Rust binary not built/present at measurement time"}
        ),
    }
    if oracle_runs:
        med = result["oracle"]["median_ms"]
        base = result["spawn_baseline_oracle_python_ms"]["median_ms"]
        result["oracle"]["median_minus_python_startup_ms"] = round(med - base, 3) if base is not None else None
        result["oracle"]["median_minus_spawn_baseline_ms"] = round(
            med - result["spawn_baseline_true_ms"]["median_ms"], 3
        )
    if rust_runs:
        med = result["rust"]["median_ms"]
        result["rust"]["median_minus_spawn_baseline_ms"] = round(
            med - result["spawn_baseline_true_ms"]["median_ms"], 3
        )
    return result


def run_with_memory(cmd: List[str], cwd: Path, timeout: float = 180.0) -> Dict[str, Any]:
    time_bin = shutil.which("/usr/bin/time") or shutil.which("time")
    if not time_bin:
        return {"status": "pending", "reason": "no /usr/bin/time binary"}
    linux = sys.platform.startswith("linux")
    full_cmd = [time_bin, "-v" if linux else "-l"] + cmd
    t0 = time.perf_counter()
    try:
        proc = subprocess.run(
            full_cmd,
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=timeout,
        )
    except Exception as exc:
        return {"status": "error", "error": f"{type(exc).__name__}: {exc}"}
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    rss_bytes = None
    if linux:
        m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", proc.stderr)
        if m:
            rss_bytes = int(m.group(1)) * 1024
    else:
        m = re.search(r"(\d+)\s+maximum resident set size", proc.stderr)
        if m:
            rss_bytes = int(m.group(1))
    return {
        "command": cmd,
        "exit_code": proc.returncode,
        "elapsed_ms": round(elapsed_ms, 3),
        "peak_rss_bytes": rss_bytes,
        "peak_rss_mb": round(rss_bytes / (1024 * 1024), 3) if rss_bytes is not None else None,
        "time_stderr_tail": proc.stderr.strip().splitlines()[-8:],
    }


def measure_memory(tmpdir: Path, env_base: Dict[str, str]) -> Dict[str, Any]:
    scenario_path = PARITY_DIR / "scenarios" / "full_vertical_slice_mixed.json"
    result: Dict[str, Any] = {
        "representative_scenario": "full_vertical_slice_mixed",
        "scenario_file": str(scenario_path.relative_to(REPO_ROOT)),
        "oracle": None,
        "rust": None,
        "sidecar_eval_reference": None,
    }
    if not scenario_path.is_file():
        result["status"] = "pending"
        result["reason"] = "representative scenario file not found"
        return result
    oracle_out = tmpdir / "mixed_oracle.json"
    result["oracle"] = run_with_memory(
        [
            str(ORACLE_PYTHON),
            str(ORACLE_RUNNER),
            "--input",
            str(scenario_path),
            "--output",
            str(oracle_out),
        ],
        REPO_ROOT,
    )
    if RUST_BIN.is_file() and os.access(str(RUST_BIN), os.X_OK):
        rust_out = tmpdir / "mixed_rust.json"
        result["rust"] = run_with_memory(
            [
                str(RUST_BIN),
                "run-scenario",
                "--input",
                str(scenario_path),
                "--output",
                str(rust_out),
            ],
            REPO_ROOT,
        )
    else:
        result["rust"] = {
            "status": "pending",
            "reason": "Rust binary not built/present at measurement time",
        }
    eval_path = PHASE2_DIR / "bridge" / "eval_measurements.json"
    if eval_path.is_file():
        try:
            ev = json.loads(eval_path.read_text(encoding="utf-8"))
            side = ev.get("sidecar") or {}
            rust_mem = result.get("rust") if isinstance(result.get("rust"), dict) else {}
            result["sidecar_eval_reference"] = {
                "source": str(eval_path.relative_to(REPO_ROOT)),
                "note": "measured by bridge EVAL subagent using real plugin_host via test host (no Rust core process)",
                "rss_mb": side.get("rss_mb"),
                "cold_start_ms": (side.get("cold_start_ms") or {}).get("median"),
                "warm_invoke_git_log_ms": side.get("warm_invoke_git_log_ms"),
                "payload_bytes": side.get("payload_bytes"),
                "rust_core_peak_rss_mb_measured_here": rust_mem.get("peak_rss_mb"),
            }
        except Exception as exc:
            result["sidecar_eval_reference"] = {"source": str(eval_path), "error": str(exc)}
    return result


def measure_tokens(tmpdir: Path, env_base: Dict[str, str]) -> Dict[str, Any]:
    scenario = PARITY_DIR / "scenarios" / "plugin_listing_manifest_parity.json"
    out = tmpdir / "plugin_listing.json"
    proc = run_cmd(
        [
            str(ORACLE_PYTHON),
            str(ORACLE_RUNNER),
            "--input",
            str(scenario),
            "--output",
            str(out),
        ],
        cwd=REPO_ROOT,
        timeout=120,
        env=env_base,
    )
    result: Dict[str, Any] = {
        "source": "oracle output for plugin_listing_manifest_parity (actual)",
        "list_plugins_budget_5000": None,
        "status_budget_5000_plugins_field_tokens": None,
        "per_plugin_manifest_and_verbs_tokens": {},
        "selected_three_discovery_subset_tokens": None,
    }
    if proc["exit_code"] != 0:
        result["status"] = "error"
        result["error"] = proc["stderr"][-500:]
        return result
    raw = json.loads(out.read_text(encoding="utf-8"))
    ops = raw.get("operations", [])
    # op[1] is verb_list_plugins(budget=5000)
    if len(ops) > 1 and ops[1].get("status") == "ok":
        resp = ops[1]["response"]
        payload = resp["payload"]
        listing = payload.get("plugins", {})
        result["list_plugins_budget_5000"] = {
            "token_estimate": resp["token_estimate"],
            "count": payload.get("count"),
            "listing_default_json_bytes": len(json.dumps(listing, ensure_ascii=True)),
            "listing_default_json_tokens_len_div_4": len(json.dumps(listing, ensure_ascii=True)) // 4,
            "payload_default_json_tokens_len_div_4": len(default_json(payload)) // 4,
        }
        subset = {k: listing[k] for k in ("gitops", "repomap", "ci") if k in listing}
        result["selected_three_discovery_subset_tokens"] = {
            "plugins": ["gitops", "repomap", "ci"],
            "listing_tokens_len_div_4": len(default_json(subset)) // 4,
        }
    if len(ops) > 0 and ops[0].get("status") == "ok":
        resp0 = ops[0]["response"]
        plugins_val = resp0["payload"].get("plugins", {})
        result["status_budget_5000_plugins_field_tokens"] = len(default_json(plugins_val)) // 4
    for op in ops:
        if op.get("op") == "plugin_manifest" and op.get("status") == "ok":
            value = op["value"]
            name = value.get("name")
            result["per_plugin_manifest_and_verbs_tokens"][name] = {
                "manifest_tokens_len_div_4": len(default_json(value.get("manifest"))) // 4,
                "verbs_tokens_len_div_4": len(default_json(value.get("verbs"))) // 4,
                "verb_count": len(value.get("verbs") or {}),
            }
    result["state_listing_note"] = (
        "status/list_plugins use the at-rest registry and do not spawn the sidecar"
    )
    return result


def default_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=True, default=str)


def measure_sidecar_rust(tmpdir: Path, env_base: Dict[str, str]) -> Dict[str, Any]:
    binary_present = RUST_BIN.is_file() and os.access(str(RUST_BIN), os.X_OK)
    if not binary_present:
        return {
            "status": "pending",
            "reason": "Rust binary not built/present at measurement time",
        }
    fixture = {
        "workspace_files": {"a.txt": "x\n"},
        "git": {
            "init": True,
            "branch": "main",
            "commit_message": "initial fixture",
            "user_name": "GKH Parity",
            "user_email": "parity@example.invalid",
            "author_date": "2026-01-01T00:00:00+00:00",
            "committer_date": "2026-01-01T00:00:00+00:00",
            "commit_all": True,
        },
    }
    cold_scenario = {
        "schema_version": "gkh-scenario/1.0",
        "id": "measurement_sidecar_cold",
        "description": "cold sidecar lazy spawn + plugin_manifest gitops",
        "session": {},
        "fixture": fixture,
        "operations": [{"op": "plugin_manifest", "args": {"plugin": "gitops"}}],
    }
    warm_scenario = {
        "schema_version": "gkh-scenario/1.0",
        "id": "measurement_sidecar_warm50",
        "description": "warm sidecar 50 sequential git_log invokes",
        "session": {},
        "fixture": fixture,
        "operations": [
            {
                "op": "plugin_invoke",
                "args": {
                    "plugin": "gitops",
                    "verb": "git_log",
                    "args": {"path": ".", "limit": 1},
                    "budget": 400,
                },
            }
            for _ in range(50)
        ],
    }
    cold_path = tmpdir / "sidecar_cold.json"
    warm_path = tmpdir / "sidecar_warm50.json"
    cold_path.write_text(json.dumps(cold_scenario, indent=2) + "\n", encoding="utf-8")
    warm_path.write_text(json.dumps(warm_scenario, indent=2) + "\n", encoding="utf-8")
    cold_out = tmpdir / "sidecar_cold_out.json"
    warm_out = tmpdir / "sidecar_warm50_out.json"
    cold = run_cmd(
        [
            str(RUST_BIN),
            "run-scenario",
            "--input",
            str(cold_path),
            "--output",
            str(cold_out),
        ],
        cwd=REPO_ROOT,
        timeout=180,
        env=env_base,
    )
    warm = run_cmd(
        [
            str(RUST_BIN),
            "run-scenario",
            "--input",
            str(warm_path),
            "--output",
            str(warm_out),
        ],
        cwd=REPO_ROOT,
        timeout=180,
        env=env_base,
    )
    warm_payload = None
    if warm["exit_code"] == 0 and warm_out.is_file():
        try:
            data = json.loads(warm_out.read_text(encoding="utf-8"))
            first_op = data.get("operations", [{}])[0]
            if first_op.get("status") == "ok":
                warm_payload = {
                    "response_payload_bytes": len(
                        json.dumps(first_op["response"]["payload"], ensure_ascii=True)
                    ),
                    "response_str_bytes": len(first_op.get("response_str", "")),
                }
        except Exception:
            pass
    return {
        "status": "measured",
        "cold_manifest_scenario": {
            "command": cold["command"],
            "exit_code": cold["exit_code"],
            "wall_ms": round(cold["elapsed_ms"], 3),
            "error": cold["error"],
        },
        "warm_50_git_log_scenario": {
            "command": warm["command"],
            "exit_code": warm["exit_code"],
            "wall_ms": round(warm["elapsed_ms"], 3),
            "per_call_ms": round(warm["elapsed_ms"] / 50.0, 3) if warm["exit_code"] == 0 else None,
            "error": warm["error"],
            "first_response_payload": warm_payload,
        },
    }


def measure_parity(tmpdir: Path, env_base: Dict[str, str]) -> Dict[str, Any]:
    selfcheck_path = PARITY_DIR / "reports" / "oracle_selfcheck.json"
    if not selfcheck_path.is_file():
        r = run_cmd(
            [
                sys.executable,
                str(PARITY_DIR / "oracle_selfcheck.py"),
                "--out",
                str(selfcheck_path),
            ],
            cwd=REPO_ROOT,
            timeout=300,
            env=env_base,
        )
        if r["exit_code"] != 0:
            return {"status": "error", "error": r["stderr"][-500:]}
    report = json.loads(selfcheck_path.read_text(encoding="utf-8"))
    scenarios = report.get("scenarios", [])
    total_ops = sum(s.get("operations", 0) for s in scenarios)
    operation_errors = sum(s.get("operation_errors", 0) for s in scenarios)
    sealed_receipts = sum(
        (s.get("seal_validation") or {}).get("checked_hashes", 0) for s in scenarios
    )
    placeholders: Dict[str, int] = {}
    diff_points = 0
    for s in scenarios:
        diff_points += s.get("diff_points") or 0
        for k, v in (s.get("normalized_placeholders") or {}).items():
            placeholders[k] = placeholders.get(k, 0) + v
    error_scenarios = sum(1 for s in scenarios if s.get("operation_errors", 0) > 0)
    ledger_scenarios = sum(
        1
        for s in scenarios
        if (s.get("ledger_diag") or {}).get("journals")
    )
    parity_report_path = PARITY_DIR / "reports" / "last_run.json"
    last_run = None
    if parity_report_path.is_file():
        try:
            pr = json.loads(parity_report_path.read_text(encoding="utf-8"))
            last_run = {
                "source": str(parity_report_path.relative_to(REPO_ROOT)),
                "generated_at": pr.get("generated_at"),
                "summary": pr.get("summary"),
            }
        except Exception as exc:
            last_run = {"source": str(parity_report_path), "error": str(exc)}
    return {
        "source": str(selfcheck_path.relative_to(REPO_ROOT)),
        "scenario_files": len(scenarios),
        "oracle_selfcheck_passed": report.get("summary", {}).get("passed"),
        "operations_executed_oracle": total_ops,
        "operations_returning_expected_errors": operation_errors,
        "scenarios_with_expected_error_ops": error_scenarios,
        "sealed_receipts_verified_by_normalizer": sealed_receipts,
        "ledger_diagnostic_scenarios": ledger_scenarios,
        "normalized_diff_points_per_side": diff_points,
        "accepted_deviation_placeholders_triggered": placeholders,
        "differential_last_run": last_run,
        "note": (
            "Differential divergences found+fixed across Rust implementers are not "
            "instrumented centrally; last_run summary is reported when present."
        ),
    }


def count_lines(path: Path) -> Optional[int]:
    if not path.is_file():
        return None
    try:
        return len(path.read_text(encoding="utf-8").splitlines())
    except Exception:
        return None


def python_api_count(path: Path) -> Dict[str, int]:
    if not path.is_file():
        return {"public_functions": 0, "classes": 0}
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"))
    except Exception:
        return {"public_functions": 0, "classes": 0}
    funcs = 0
    classes = 0
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and not node.name.startswith("_"):
            funcs += 1
        if isinstance(node, ast.ClassDef) and not node.name.startswith("_"):
            classes += 1
    return {"public_functions": funcs, "classes": classes}


def rust_api_count(path: Path) -> Dict[str, int]:
    if not path.is_file():
        return {"public_functions": 0, "public_items": 0}
    text = path.read_text(encoding="utf-8")
    funcs = len(re.findall(r"\bpub\s+(?:async\s+)?fn\s+[A-Za-z0-9_]+", text))
    items = len(
        re.findall(
            r"\bpub\s+(?:async\s+)?(?:fn|struct|enum|trait|type|const|static|mod)\s+[A-Za-z0-9_]+",
            text,
        )
    )
    return {"public_functions": funcs, "public_items": items}


def kernel_slice_python_loc(path: Path) -> Optional[Dict[str, Any]]:
    if not path.is_file():
        return None
    text = path.read_text(encoding="utf-8")
    try:
        tree = ast.parse(text)
    except Exception:
        return None
    wanted = {
        "connect",
        "status",
        "read",
        "write",
        "patch",
        "edit",
        "exec",
        "search",
        "audit_deliverables",
        "open_thread",
        "close_thread",
        "recall_thread",
        "inspect_node",
        "compile_context",
        "list_plugins",
        "_archive_db",
        "_resolve_write_target",
        "_dbs",
        "_run",
        "ledger_append",
        "ledger_verify",
    }
    spans: List[Tuple[int, int]] = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in wanted:
            spans.append((node.lineno, getattr(node, "end_lineno", node.lineno)))
        if isinstance(node, ast.ClassDef) and node.name == "Kernel":
            for sub in node.body:
                if isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef)) and sub.name in wanted:
                    spans.append((sub.lineno, getattr(sub, "end_lineno", sub.lineno)))
    lines = set()
    for a, b in spans:
        lines.update(range(a, b + 1))
    return {
        "full_file_loc": len(text.splitlines()),
        "slice_functions_found": len(spans),
        "slice_loc_union": len(lines),
        "slice_names": sorted(wanted),
    }


def unsafe_metrics_for_files(rust_files: List[Path], src_root: Path) -> Dict[str, Any]:
    occurrences = 0
    unsafe_lines = 0
    ffi_functions = 0
    for path in rust_files:
        if not path.is_file():
            continue
        rel = str(path.relative_to(src_root)) if src_root in path.parents else path.name
        text = path.read_text(encoding="utf-8")
        masked = audit_unsafe.mask_rust(text)
        offs = [m.start() for m in re.finditer(r"\bunsafe\b", masked)]
        occurrences += len(offs)
        line_numbers = set(audit_unsafe.line_of_offset(masked, off) for off in offs)
        unsafe_lines += len(line_numbers)
        if rel == "sqlite.rs":
            ffi_functions = len(set(re.findall(r"\bfn\s+(sqlite3_[A-Za-z0-9_]+)", masked)))
    return {
        "unsafe_occurrences": occurrences,
        "unsafe_keyword_lines": unsafe_lines,
        "ffi_functions": ffi_functions,
    }


def collect_code_metrics() -> List[Dict[str, Any]]:
    modules_spec = [
        {
            "module": "json",
            "oracle_files": [],
            "oracle_note": "Python stdlib json (no dedicated oracle module); canonical/default/pretty call sites in receipts.py, responses.py, ledger.py",
            "rust_files": ["src/json.rs"],
            "parity_cases": ["C01", "C05", "C12", "C13", "C15", "C17", "C23", "C24"],
        },
        {
            "module": "receipts",
            "oracle_files": ["receipts.py"],
            "rust_files": ["src/receipts.rs"],
            "parity_cases": ["C01", "C02", "C03", "C04", "C17", "C25", "C27"],
        },
        {
            "module": "responses",
            "oracle_files": ["responses.py"],
            "rust_files": ["src/responses.rs"],
            "parity_cases": ["C05", "C06", "C23", "C24", "C30", "C31"],
        },
        {
            "module": "context_graph_sqlite",
            "oracle_files": ["context_graph.py"],
            "rust_files": ["src/context_graph.rs", "src/sqlite.rs"],
            "parity_cases": ["C07", "C08", "C09", "C10", "C11", "C35"],
        },
        {
            "module": "ledger",
            "oracle_files": ["ledger.py"],
            "rust_files": ["src/ledger.rs"],
            "parity_cases": ["C12", "C13", "C14", "C15", "C35"],
        },
        {
            "module": "kernel_verbs",
            "oracle_files": ["kernel.py"],
            "rust_files": ["src/kernel.rs"],
            "parity_cases": ["C11", "C17", "C18", "C19", "C20", "C21", "C22", "C23", "C24", "C27", "C35"],
            "kernel_slice": True,
        },
        {
            "module": "audit",
            "oracle_files": ["audit.py"],
            "rust_files": ["src/audit.rs"],
            "parity_cases": ["C25", "C26", "C27", "C28", "C35"],
        },
        {
            "module": "scenario_snapshot",
            "oracle_files": [],
            "oracle_extra_files": [PARITY_DIR / "oracle_runner.py"],
            "oracle_note": "No built-in oracle scenario runner; Python reference is phase2/parity/oracle_runner.py implementing PARITY_CONTRACT §3/§4/§6",
            "rust_files": ["src/scenario.rs", "src/main.rs"],
            "parity_cases": ["all 34 scenarios"],
        },
        {
            "module": "plugins",
            "oracle_files": ["plugins/__init__.py"],
            "oracle_note": "Registry/PluginManager/PluginHandle in plugins/__init__.py; in-scope real modules plugins/{gitops,repomap,ci}.py remain unmodified oracle code",
            "rust_files": ["src/plugins.rs"],
            "parity_cases": ["C29", "C30", "C31", "C32", "C33", "C34", "C35"],
        },
        {
            "module": "bridge",
            "oracle_files": [],
            "oracle_note": "New boundary protocol (BRIDGE_PROTOCOL.md); wraps oracle PluginContext/PluginHandle semantics; no existing Python file is ported 1:1",
            "rust_files": ["src/bridge.rs"],
            "parity_cases": ["C29", "C30", "C31", "C32", "C33", "C34", "C35"],
        },
        {
            "module": "plugin_host.py",
            "oracle_files": [],
            "oracle_note": "New persistent Python sidecar wrapping real unmodified oracle plugin modules via grounded-kernel/src",
            "oracle_extra_files": [PHASE2_DIR / "bridge" / "plugin_host.py"],
            "rust_files": [],
            "parity_cases": ["C29", "C30", "C31", "C32", "C33", "C34", "C35"],
        },
    ]

    src_root = CORE_RS / "src"
    test_files = sorted((CORE_RS / "tests").glob("*.rs")) if (CORE_RS / "tests").is_dir() else []
    rust_test_counts: Dict[str, int] = {}
    for tf in test_files:
        try:
            rust_test_counts[tf.name] = len(
                re.findall(r"#\[test\]", tf.read_text(encoding="utf-8"))
            )
        except Exception:
            rust_test_counts[tf.name] = 0
    inline_tests_total = 0
    if src_root.is_dir():
        for rf in src_root.rglob("*.rs"):
            try:
                inline_tests_total += len(
                    re.findall(r"#\[test\]", rf.read_text(encoding="utf-8"))
                )
            except Exception:
                pass

    unsafe_errors, unsafe_report = audit_unsafe.audit(src_root) if src_root.is_dir() else (["no src"], [])
    rows: List[Dict[str, Any]] = []
    for spec in modules_spec:
        oracle_paths = [ORACLE_SRC / f for f in spec["oracle_files"]]
        oracle_extra = spec.get("oracle_extra_files") or []
        rust_paths = [CORE_RS / f for f in spec["rust_files"]]
        oracle_locs = [count_lines(p) for p in oracle_paths if p.is_file()]
        oracle_extra_locs = [count_lines(p) for p in oracle_extra if p.is_file()]
        rust_locs = [count_lines(p) for p in rust_paths if p.is_file()]
        oracle_loc = sum(oracle_locs) if oracle_locs else None
        oracle_extra_loc = sum(oracle_extra_locs) if oracle_extra_locs else None
        rust_loc = sum(rust_locs) if rust_locs else None
        py_api = {"public_functions": 0, "classes": 0}
        for p in oracle_paths + oracle_extra:
            if p.is_file():
                c = python_api_count(p)
                py_api["public_functions"] += c["public_functions"]
                py_api["classes"] += c["classes"]
        rs_api = {"public_functions": 0, "public_items": 0}
        for p in rust_paths:
            if p.is_file():
                c = rust_api_count(p)
                rs_api["public_functions"] += c["public_functions"]
                rs_api["public_items"] += c["public_items"]
        row: Dict[str, Any] = {
            "module": spec["module"],
            "oracle_source_files": [str(p.relative_to(REPO_ROOT)) if p.is_absolute() and REPO_ROOT in p.parents else str(p) for p in oracle_paths],
            "oracle_extra_source_files": [str(p.relative_to(REPO_ROOT)) for p in oracle_extra],
            "oracle_note": spec.get("oracle_note"),
            "oracle_loc": oracle_loc,
            "oracle_extra_loc": oracle_extra_loc,
            "rust_files": [str(p.relative_to(REPO_ROOT)) for p in rust_paths],
            "rust_files_present": [p.is_file() for p in rust_paths],
            "rust_loc": rust_loc,
            "rust_missing_files": [str(p.relative_to(REPO_ROOT)) for p in rust_paths if not p.is_file()],
            "loc_ratio_rust_over_oracle": round(rust_loc / oracle_loc, 3) if (rust_loc is not None and oracle_loc) else None,
            "oracle_public_api": py_api,
            "rust_public_api": rs_api,
            "rust_unsafe": unsafe_metrics_for_files(rust_paths, src_root) if src_root.is_dir() else None,
            "parity_cases_touching": spec["parity_cases"],
            "parity_case_count": len(spec["parity_cases"]),
            "rust_tests_total": len(test_files) > 0,
            "elapsed_hours": None,
            "oracle_reading_iterations": None,
            "effort_note": "elapsed implementer hours/oracle-reading iterations were not instrumented by the harness owner",
            "divergences_found_during_port": None,
            "divergence_note": "central divergence log lives in differential last_run report when available; individual implementer iteration notes were not supplied",
        }
        if spec.get("kernel_slice"):
            ks = kernel_slice_python_loc(ORACLE_SRC / "kernel.py")
            row["oracle_slice"] = ks
        rows.append(row)

    summary = {
        "oracle_total_loc": None,
        "rust_total_loc": None,
        "rust_sources_present": str(src_root.is_dir()),
        "rust_src_file_count": len(list(src_root.rglob("*.rs"))) if src_root.is_dir() else 0,
        "rust_test_files": [str(tf.relative_to(REPO_ROOT)) for tf in test_files],
        "rust_test_fn_counts_by_file": rust_test_counts,
        "rust_inline_test_fn_count": inline_tests_total,
        "unsafe_audit_errors": unsafe_errors,
        "unsafe_audit_report": unsafe_report,
        "missing_rust_files": [
            str((src_root / name).relative_to(REPO_ROOT))
            for name in (
                "json.rs",
                "receipts.rs",
                "responses.rs",
                "context_graph.rs",
                "sqlite.rs",
                "ledger.rs",
                "kernel.rs",
                "audit.rs",
                "scenario.rs",
                "main.rs",
                "plugins.rs",
                "bridge.rs",
            )
            if not (src_root / name).is_file()
        ],
    }
    if ORACLE_SRC.is_dir():
        summary["oracle_total_loc"] = sum(
            count_lines(p) or 0 for p in ORACLE_SRC.rglob("*.py")
        )
    if src_root.is_dir():
        summary["rust_total_loc"] = sum(
            count_lines(p) or 0 for p in src_root.rglob("*.rs")
        )
    return rows, summary


def estimate_remaining_work() -> Dict[str, Any]:
    oracle_py_files = sorted(ORACLE_SRC.rglob("*.py")) if ORACLE_SRC.is_dir() else []
    total_files = len(oracle_py_files)
    total_loc = sum(count_lines(p) or 0 for p in oracle_py_files)
    kernel_path = ORACLE_SRC / "kernel.py"
    verbs = []
    if kernel_path.is_file():
        text = kernel_path.read_text(encoding="utf-8")
        m = re.search(r"^VERBS\s*=\s*\{(.*?)^\}", text, re.M | re.S)
        if m:
            verbs = re.findall(r'^\s*"([A-Za-z0-9_]+)"\s*:', m.group(1), re.M)
    in_scope_verbs = [
        "read", "edit", "write", "patch", "exec", "status", "search",
        "audit_deliverables", "ledger_append", "ledger_verify",
        "open_thread", "close_thread", "recall_thread", "inspect_node",
        "compile_context", "list_plugins",
    ]
    in_scope_plugins = ["git_status", "git_diff", "git_log", "ci", "map_repo"]
    covered = set(in_scope_verbs) | set(in_scope_plugins)
    remaining = [v for v in verbs if v not in covered]
    return {
        "oracle_python_files_total": total_files,
        "oracle_python_loc_total": total_loc,
        "kernel_verb_count_total": len(verbs),
        "in_scope_core_verb_count": len(in_scope_verbs),
        "in_scope_plugin_verb_count": len(in_scope_plugins),
        "remaining_verb_count_est": len(remaining),
        "remaining_verbs_est": remaining,
        "confidence": "medium-low: LOC per verb varies widely (some verbs wrap large plugins/daemons)",
        "methodology_note": (
            "Extrapolation based on actual oracle package file/LOC counts and VERBS "
            "registry size; not a schedule commitment. Dynamic plugin compilation, "
            "live atheneum/magellan/mirage/memoria/web/envoy/llmgrep services, LLM "
            "endpoints/router, daemon HTTP, CLI formatting, guards/hooks/worktrees "
            "and MechanicalTaskLedger remain out-of-slice per README §5 gaps."
        ),
        "top_risks": [
            "G-03 dynamic plugin code execution/sandboxing is a new security design, not a port.",
            "G-07 live external CLI/service integrations require host services and fixtures not in the slice.",
            "G-09 Python float exponent formatting and wider Unicode/whitespace edge cases may surface in out-of-slice verbs.",
        ],
    }


def measure_cargo_tests() -> Dict[str, Any]:
    manifest = CORE_RS / "Cargo.toml"
    if not manifest.is_file():
        return {"status": "pending", "reason": "Cargo.toml not present"}
    src_present = (CORE_RS / "src").is_dir()
    has_tests = False
    if src_present:
        for p in (CORE_RS / "src").rglob("*.rs"):
            try:
                if "#[test]" in p.read_text(encoding="utf-8"):
                    has_tests = True
                    break
            except Exception:
                pass
    if not has_tests and (CORE_RS / "tests").is_dir():
        has_tests = any(
            "#[test]" in p.read_text(encoding="utf-8", errors="replace")
            for p in (CORE_RS / "tests").rglob("*.rs")
        )
    if not has_tests:
        return {"status": "pending", "reason": "no Rust #[test] functions present yet"}
    r = run_cmd(
        ["cargo", "test", "--locked", "--offline"],
        cwd=CORE_RS,
        timeout=300,
    )
    result_lines = [
        line.strip()
        for line in r["stdout"].splitlines()
        if line.strip().startswith("test result:")
    ]
    passed = 0
    failed = 0
    for line in result_lines:
        m = re.search(r"(\d+) passed", line)
        if m:
            passed += int(m.group(1))
        m = re.search(r"(\d+) failed", line)
        if m:
            failed += int(m.group(1))
    return {
        "status": "measured" if r["exit_code"] == 0 else "failed",
        "command": ["cargo", "test", "--locked", "--offline"],
        "exit_code": r["exit_code"],
        "passed": passed if result_lines else None,
        "failed": failed if result_lines else None,
        "result_lines": result_lines,
        "elapsed_ms": round(r["elapsed_ms"], 3),
        "stderr_tail": r["stderr"].strip()[-500:] if r["stderr"] else "",
        "error": r["error"],
    }


def build_docs(data: Dict[str, Any]) -> Tuple[str, str]:
    env = data["environment"]
    rt = data["runtime"]
    par = data["parity"]
    lines: List[str] = []
    lines.append("# Phase 2 Measurements")
    lines.append("")
    lines.append(f"Generated: `{data['generated_at']}`")
    lines.append("")
    lines.append("All numbers below were produced by `phase2/measurements/collect_measurements.py`")
    lines.append("on this host from real commands; any item marked `pending` was not measured")
    lines.append("(reason included); all other values are actual measurements, not fabricated.")
    lines.append("")
    lines.append("")
    lines.append("## Environment")
    lines.append("")
    lines.append("| Field | Value |")
    lines.append("| :--- | :--- |")
    for key in (
        "os",
        "kernel_release",
        "arch",
        "cpu_model",
        "rustc",
        "cargo",
        "git",
        "python_system",
        "python_oracle",
        "python_oracle_executable",
        "sqlite_version_oracle",
        "sqlite_version_system_python",
    ):
        lines.append(f"| {key} | {env.get(key)} |")
    lines.append("")
    lines.append("## Oracle integrity (submodule + conformance)")
    lines.append("")
    oi = data["oracle_integrity"]
    lines.append(f"- Submodule expected HEAD: `{EXPECTED_HEAD}`")
    lines.append(
        f"- Before: HEAD `{oi['before']['submodule']['head']}` "
        f"clean={oi['before']['submodule']['clean']} "
        f"conformance=`{oi['before']['conformance']['summary_line']}` "
        f"exit={oi['before']['conformance']['exit_code']}"
    )
    lines.append(
        f"- After: HEAD `{oi['after']['submodule']['head']}` "
        f"clean={oi['after']['submodule']['clean']} "
        f"conformance=`{oi['after']['conformance']['summary_line']}` "
        f"exit={oi['after']['conformance']['exit_code']}"
    )
    lines.append(f"- Receipt: `{oi['receipt_path']}`")
    lines.append("")
    lines.append("## Startup")
    lines.append("")
    st = rt["startup"]
    lines.append(f"- Rust binary present: `{st['binary_present']}` (`{st['binary']}`)")
    lines.append(
        f"- Spawn baseline `/usr/bin/true` median: "
        f"{st['spawn_baseline_true_ms']['median_ms']} ms"
    )
    lines.append(
        f"- Oracle Python `-c pass` baseline median: "
        f"{st['spawn_baseline_oracle_python_ms']['median_ms']} ms"
    )
    lines.append("")
    lines.append("| Measurement | median ms | min ms | max ms | runs |")
    lines.append("| :--- | ---: | ---: | ---: | --- |")
    for label, key in (
        ("oracle_runner empty verb_status scenario", ("oracle",)),
        ("gkh-core-rs --version", ("rust_version_startup",)),
        ("gkh-core-rs run-scenario empty verb_status", ("rust",)),
    ):
        cur: Any = st
        for k in key:
            cur = cur.get(k) if isinstance(cur, dict) else None
        if isinstance(cur, dict) and cur.get("median_ms") is not None:
            lines.append(
                f"| {label} | {cur['median_ms']} | {cur['min_ms']} | {cur['max_ms']} | "
                f"{len(cur.get('runs_ms', []))} |"
            )
        else:
            reason = cur.get("reason") if isinstance(cur, dict) else "not available"
            lines.append(f"| {label} | pending: {reason} | - | - | - |")
    if isinstance(st.get("oracle"), dict) and st["oracle"].get("median_ms") is not None:
        lines.append("")
        lines.append(
            f"- Oracle empty scenario median minus bare Python `-c pass` baseline: "
            f"{st['oracle'].get('median_minus_python_startup_ms')} ms "
            f"(import cost included; raw diff vs `/usr/bin/true`: "
            f"{st['oracle'].get('median_minus_spawn_baseline_ms')} ms)"
        )
    if isinstance(st.get("rust"), dict) and st["rust"].get("median_ms") is not None:
        lines.append(
            f"- Rust empty scenario median minus `/usr/bin/true` spawn baseline: "
            f"{st['rust'].get('median_minus_spawn_baseline_ms')} ms"
        )
    lines.append("")
    lines.append("## Memory (peak RSS, representative mixed scenario)")
    lines.append("")
    mem = rt["memory"]
    for side in ("oracle", "rust"):
        m = mem.get(side)
        if isinstance(m, dict) and m.get("peak_rss_mb") is not None:
            lines.append(
                f"- {side}: {m['peak_rss_mb']} MB ({m['peak_rss_bytes']} bytes), "
                f"wall {m['elapsed_ms']} ms, exit {m['exit_code']}"
            )
        elif isinstance(m, dict) and m.get("status") == "pending":
            lines.append(f"- {side}: pending ({m.get('reason')})")
        else:
            lines.append(f"- {side}: {m}")
    side_ref = mem.get("sidecar_eval_reference")
    if isinstance(side_ref, dict) and side_ref.get("rss_mb"):
        lines.append(
            f"- Sidecar RSS reference (bridge EVAL, {side_ref.get('source')}): "
            f"{json.dumps(side_ref.get('rss_mb'))}"
        )
    lines.append("")
    lines.append("## Sidecar")
    lines.append("")
    side = rt.get("sidecar_eval_reference")
    if isinstance(side, dict):
        lines.append(f"- Reference measurements: `{side.get('source')}` ({side.get('note')})")
        lines.append(f"  - cold start median: `{side.get('cold_start_ms')}` ms")
        warm = side.get("warm_invoke_git_log_ms") or {}
        if isinstance(warm, dict):
            lines.append(
                f"  - warm git_log 50 calls: median {warm.get('median')} ms, "
                f"avg {warm.get('per_call_avg')} ms/call, total {warm.get('total_50')} ms"
            )
        lines.append(f"  - payload bytes: `{json.dumps(side.get('payload_bytes'))}`")
        if side.get("rust_core_peak_rss_mb_measured_here") is not None:
            lines.append(
                f"  - Rust core peak RSS measured in this collection: "
                f"{side.get('rust_core_peak_rss_mb_measured_here')} MB"
            )
    lines.append("")
    side_rust = rt.get("sidecar_rust_measurement") or {}
    if side_rust.get("status") == "measured":
        lines.append(
            f"- Rust-driven cold manifest scenario: {side_rust['cold_manifest_scenario']['wall_ms']} ms "
            f"(exit {side_rust['cold_manifest_scenario']['exit_code']})"
        )
        warm_s = side_rust["warm_50_git_log_scenario"]
        lines.append(
            f"- Rust-driven warm 50 git_log scenario: {warm_s['wall_ms']} ms total, "
            f"{warm_s['per_call_ms']} ms/call (exit {warm_s['exit_code']})"
        )
    else:
        lines.append(
            f"- Rust-driven sidecar scenarios: pending ({side_rust.get('reason', side_rust.get('status'))})"
        )
    lines.append("")
    lines.append("## Token economy")
    lines.append("")
    tok = rt["tokens"]
    lines.append(f"- Source: {tok.get('source')}")
    lp = tok.get("list_plugins_budget_5000")
    if isinstance(lp, dict):
        lines.append(
            f"- `verb_list_plugins(budget=5000)`: token_estimate={lp.get('token_estimate')}, "
            f"count={lp.get('count')}, listing default_json bytes={lp.get('listing_default_json_bytes')}, "
            f"listing estimate={lp.get('listing_default_json_tokens_len_div_4')} tokens"
        )
    lines.append(
        f"- `verb_status(budget=5000)` plugins field estimate: "
        f"{tok.get('status_budget_5000_plugins_field_tokens')} tokens"
    )
    sub = tok.get("selected_three_discovery_subset_tokens")
    if isinstance(sub, dict):
        lines.append(
            f"- Selected-three listing subset ({', '.join(sub.get('plugins', []))}): "
            f"{sub.get('listing_tokens_len_div_4')} tokens"
        )
    per = tok.get("per_plugin_manifest_and_verbs_tokens") or {}
    if per:
        lines.append("")
        lines.append("| Plugin | manifest tokens | verbs tokens | verb count |")
        lines.append("| :--- | ---: | ---: | ---: |")
        for name in sorted(per):
            v = per[name]
            lines.append(
                f"| {name} | {v['manifest_tokens_len_div_4']} | "
                f"{v['verbs_tokens_len_div_4']} | {v['verb_count']} |"
            )
    lines.append(f"- Note: {tok.get('state_listing_note')}")
    lines.append("")
    lines.append("## Parity metrics")
    lines.append("")
    lines.append("| Metric | Value |")
    lines.append("| :--- | ---: |")
    for key in (
        "scenario_files",
        "oracle_selfcheck_passed",
        "operations_executed_oracle",
        "operations_returning_expected_errors",
        "scenarios_with_expected_error_ops",
        "sealed_receipts_verified_by_normalizer",
        "ledger_diagnostic_scenarios",
        "normalized_diff_points_per_side",
    ):
        lines.append(f"| {key} | {par.get(key)} |")
    lines.append("")
    ph = par.get("accepted_deviation_placeholders_triggered") or {}
    if ph:
        lines.append(
            "- Accepted-deviation placeholders observed in normalized oracle outputs: "
            + ", ".join(f"`{k}`={v}" for k, v in sorted(ph.items()))
        )
    if par.get("differential_last_run"):
        lines.append(
            f"- Differential last run: `{json.dumps(par['differential_last_run'])}`"
        )
    else:
        lines.append(
            "- Differential last run report: pending (Rust binary not present at collection time)"
        )
    lines.append(f"- {par.get('note')}")
    lines.append("")
    lines.append("## Rust test counts")
    lines.append("")
    ct = rt.get("cargo_tests") or {}
    if ct.get("status") == "measured":
        lines.append(
            f"- `cargo test --locked --offline`: exit {ct.get('exit_code')}, "
            f"passed {ct.get('passed')}, failed {ct.get('failed')}, "
            f"elapsed {ct.get('elapsed_ms')} ms"
        )
    else:
        lines.append(
            f"- `cargo test --locked --offline`: {ct.get('status', 'pending')} "
            f"({ct.get('reason') or ct.get('error') or ct.get('exit_code')})"
        )
    cm = data.get("code_metrics_summary") or {}
    lines.append(
        f"- Rust source files present: {cm.get('rust_src_file_count')}, "
        f"Rust LOC: {cm.get('rust_total_loc')}, oracle package Python LOC: {cm.get('oracle_total_loc')}"
    )
    lines.append(
        f"- Rust test functions in tests/: {sum((cm.get('rust_test_fn_counts_by_file') or {}).values())} "
        f"across {len(cm.get('rust_test_fn_counts_by_file') or {})} files; "
        f"inline #[test] count: {cm.get('rust_inline_test_fn_count')}"
    )
    lines.append("")
    lines.append("## Failure modes exercised by scenarios")
    lines.append("")
    for line in data.get("failure_modes") or []:
        lines.append(f"- {line}")
    lines.append("")
    lines.append("## Notes / limitations")
    lines.append("")
    for note in data.get("notes") or []:
        lines.append(f"- {note}")
    lines.append("")
    measurements_md = "\n".join(lines) + "\n"

    # COMPLEXITY.md
    c: List[str] = []
    c.append("# Phase 2 Migration Complexity")
    c.append("")
    c.append(f"Generated: `{data['generated_at']}`")
    c.append("")
    c.append("LOC counts are actual file line counts at collection time; missing Rust files are")
    c.append("reported explicitly. Ratios are `rust_loc / oracle_loc` where both exist. Elapsed")
    c.append("implementer hours and oracle-reading iterations were not instrumented centrally and")
    c.append("are recorded as `null` rather than invented.")
    c.append("")
    c.append("| Module | Oracle source(s) | Oracle LOC | Oracle extras LOC | Rust files | Rust LOC | Rust/Oracle | Rust missing | Public API (Py / Rust) | Unsafe occ/lines, FFI fns | Parity cases |")
    c.append("| :--- | :--- | ---: | ---: | :--- | ---: | ---: | :--- | :--- | :--- | :--- |")
    for r in data["code_metrics"]:
        oracle_srcs = ", ".join(r["oracle_source_files"]) or "(none; see note)"
        if r.get("oracle_extra_source_files"):
            oracle_srcs += " + " + ", ".join(r["oracle_extra_source_files"])
        oracle_srcs = oracle_srcs.replace("|", "\\|")
        rust_files_s = ", ".join(Path(p).name for p in r["rust_files"]) or "(none)"
        missing = ", ".join(Path(p).name for p in r["rust_missing_files"]) or "-"
        api = (
            f"{r['oracle_public_api']['public_functions']} fn/"
            f"{r['oracle_public_api']['classes']} cls / "
            f"{r['rust_public_api']['public_functions']} fn/"
            f"{r['rust_public_api']['public_items']} items"
        )
        unsafe = r.get("rust_unsafe") or {}
        unsafe_s = (
            f"{unsafe.get('unsafe_occurrences')}/{unsafe.get('unsafe_keyword_lines')}, "
            f"FFI {unsafe.get('ffi_functions')}"
            if unsafe
            else "-"
        )
        def _fmt_loc(value):
            return "n/a" if value is None else str(value)

        c.append(
            f"| {r['module']} | {oracle_srcs} | {_fmt_loc(r['oracle_loc'])} | "
            f"{_fmt_loc(r['oracle_extra_loc'])} | {rust_files_s} | "
            f"{_fmt_loc(r['rust_loc'])} | "
            f"{_fmt_loc(r['loc_ratio_rust_over_oracle'])} | {missing} | {api} | {unsafe_s} | "
            f"{len(r['parity_cases_touching'])} |"
        )
    c.append("")
    c.append("## Per-module notes")
    c.append("")
    for r in data["code_metrics"]:
        c.append(f"### `{r['module']}`")
        c.append("")
        if r.get("oracle_note"):
            c.append(f"- Oracle mapping: {r['oracle_note']}")
        if r.get("oracle_slice"):
            sl = r["oracle_slice"]
            c.append(
                f"- Kernel slice functions found: {sl['slice_functions_found']}; "
                f"union slice LOC: {sl['slice_loc_union']} (full kernel.py LOC: {sl['full_file_loc']})"
            )
        c.append(
            f"- Parity cases touching: {', '.join(r['parity_cases_touching'])}"
        )
        c.append(
            "- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); "
            "divergences found during port: not centrally logged (see differential report when present)."
        )
        if r["rust_missing_files"]:
            c.append(
                "- Missing Rust files at collection time: "
                + ", ".join(r["rust_missing_files"])
            )
        c.append("")
    c.append("## Unsafe / FFI audit")
    c.append("")
    c.append(f"- Unsafe audit errors: {data['code_metrics_summary'].get('unsafe_audit_errors')}")
    for line in data["code_metrics_summary"].get("unsafe_audit_report") or []:
        c.append(f"- {line}")
    c.append("")
    c.append("## Remaining work and risk estimate")
    c.append("")
    rem = data.get("remaining_work") or {}
    c.append(f"- Oracle package Python files/LOC total: {rem.get('oracle_python_files_total')} / {rem.get('oracle_python_loc_total')}")
    c.append(
        f"- Kernel VERBS registry count: {rem.get('kernel_verb_count_total')} "
        f"(in-scope core verbs {rem.get('in_scope_core_verb_count')}, plugin verbs {rem.get('in_scope_plugin_verb_count')}); "
        f"remaining estimated: {rem.get('remaining_verb_count_est')}"
    )
    c.append(f"- Confidence: {rem.get('confidence')}")
    c.append(f"- Methodology: {rem.get('methodology_note')}")
    c.append("- Top risks:")
    for risk in rem.get("top_risks") or []:
        c.append(f"  - {risk}")
    c.append("")
    complexity_md = "\n".join(c) + "\n"
    return measurements_md, complexity_md


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Collect Phase 2 measurements")
    parser.add_argument("--skip-cargo-tests", action="store_true")
    ns = parser.parse_args(argv)

    tmpdir = Path(tempfile.mkdtemp(prefix="gkh-measurements-"))
    try:
        env_base = dict(os.environ)
        env_base.pop("GKH_PARITY_KEEP_TMP", None)
        environment = measure_environment()
        before_sm = submodule_state()
        before_conf = run_conformance()
        startup = measure_startup(tmpdir, env_base)
        memory = measure_memory(tmpdir, env_base)
        tokens = measure_tokens(tmpdir, env_base)
        sidecar_rust = measure_sidecar_rust(tmpdir, env_base)
        parity = measure_parity(tmpdir, env_base)
        code_metrics, code_metrics_summary = collect_code_metrics()
        remaining_work = estimate_remaining_work()
        cargo_tests = (
            {"status": "skipped", "reason": "--skip-cargo-tests"}
            if ns.skip_cargo_tests
            else measure_cargo_tests()
        )
        after_sm = submodule_state()
        after_conf = run_conformance()

        receipt = {
            "schema_version": "gkh-oracle-conformance-receipt/1.0",
            "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(),
            "expected_submodule_head": EXPECTED_HEAD,
            "before": {
                "submodule": before_sm,
                "conformance": before_conf,
            },
            "after": {
                "submodule": after_sm,
                "conformance": after_conf,
            },
        }
        receipt_path = MEASUREMENTS_DIR / "oracle_receipt.json"
        receipt_path.write_text(json.dumps(receipt, ensure_ascii=True, indent=2) + "\n", encoding="utf-8")

        sidecar_eval_reference = memory.get("sidecar_eval_reference")
        failure_modes = [
            "missing executable (C04 receipts_run_missing_exec, C21 verb_exec missing exe)",
            "timeout/process-group kill + TIMEOUT marker (C03, C21)",
            "corrupt/tampered/sequence-gap/linkage ledger journals (C13-C15)",
            "audit FAIL / INCONCLUSIVE / claim failure / banned-pattern hits (C25-C28, C35)",
            "plugin unknown plugin/verb errors and budget truncation (C29, C31)",
            "plugin honest unavailable on non-git / missing repo path (C34)",
            "context negative errors and rejected-thread isolation (C08, C10)",
            "read saturation/cache/LRU and containment/symlink refusals (C18, C19)",
            "bridge policy denials/quarantine/lifecycle are asserted in Rust bridge tests (G-11/D-04), not parity scenarios",
        ]
        pending_note = (
            "All feasible Rust measurements were collected with "
            "phase2/core-rs/target/debug/gkh-core-rs; any remaining pending fields "
            "carry an explicit reason in the JSON."
            if startup["binary_present"]
            else "Rust measurements marked pending require re-running this script after `cargo build --locked --offline` produces phase2/core-rs/target/debug/gkh-core-rs."
        )
        notes = [
            pending_note,
            "C16 (ledger_atheneum_stub) is a documented Phase 2 stretch case (README gap G-07) and is intentionally not in phase2/parity/scenarios; see phase2/parity/stretch/README.md.",
            "Oracle scenarios are differential-pinned; C24's literal three same-span reads trigger hot-cache/saturation semantics in the oracle (documented in report notes), and C21 op7 has no shrinkable field at budget 1 so the oracle returns truncated=false.",
            "C28 invalid scan_scope/claims validation cannot be a valid scenario because scenario.schema.json restricts scan_scope to diff/repo and claims to typed objects; covered by Rust unit tests per CASES.",
            "Full grounded-kernel Python unittest suite contains host/fixture-dependent tests (e.g. missing local magellan DB) that fail independently of Phase 2; CI runs verified standalone relevant modules plus 19/19 conformance.",
        ]
        data = {
            "schema_version": "gkh-phase2-measurements/1.0",
            "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(),
            "environment": environment,
            "oracle_integrity": {
                "expected_submodule_head": EXPECTED_HEAD,
                "before": {"submodule": before_sm, "conformance": before_conf},
                "after": {"submodule": after_sm, "conformance": after_conf},
                "receipt_path": str(receipt_path.relative_to(REPO_ROOT)),
            },
            "runtime": {
                "startup": startup,
                "memory": memory,
                "sidecar_eval_reference": sidecar_eval_reference,
                "sidecar_rust_measurement": sidecar_rust,
                "tokens": tokens,
                "cargo_tests": cargo_tests,
            },
            "parity": parity,
            "code_metrics": code_metrics,
            "code_metrics_summary": code_metrics_summary,
            "remaining_work": remaining_work,
            "failure_modes": failure_modes,
            "notes": notes,
        }
        measurements_md, complexity_md = build_docs(data)
        json_text = json.dumps(data, ensure_ascii=True, indent=2) + "\n"
        (MEASUREMENTS_DIR / "measurements.json").write_text(json_text, encoding="utf-8")
        (MEASUREMENTS_DIR / "phase2-metrics.json").write_text(json_text, encoding="utf-8")
        (MEASUREMENTS_DIR / "MEASUREMENTS.md").write_text(measurements_md, encoding="utf-8")
        (MEASUREMENTS_DIR / "COMPLEXITY.md").write_text(complexity_md, encoding="utf-8")
        print(f"wrote {MEASUREMENTS_DIR / 'measurements.json'}")
        print(f"wrote {MEASUREMENTS_DIR / 'MEASUREMENTS.md'}")
        print(f"wrote {MEASUREMENTS_DIR / 'COMPLEXITY.md'}")
        print(f"wrote {receipt_path}")
        print("conformance before:", before_conf["summary_line"])
        print("conformance after:", after_conf["summary_line"])
        print("submodule clean before/after:", before_sm["clean"], after_sm["clean"])
        print("rust binary present:", startup["binary_present"])
        return 0
    finally:
        shutil.rmtree(tmpdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
