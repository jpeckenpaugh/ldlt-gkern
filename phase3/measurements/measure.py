#!/usr/bin/env python3
"""Actual Phase 3 measurements: startup, per-language latency/RSS, extraction
overhead, observation/token overhead, prompt sizes, and conformance/security
status.

No LLM/network calls. When the host/runtimes are not available the script writes
an honest `PENDING` report with null fields and exits 2; it never fabricates
numbers. Re-run after the host is built (`--build` builds offline).
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import platform
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
PHASE3 = os.path.dirname(HERE)
REPO = os.path.dirname(PHASE3)
EVAL_DIR = os.path.join(PHASE3, "eval")
CASES = os.path.join(HERE, "cases")
OUT_JSON = os.path.join(HERE, "latest.json")
OUT_MD = os.path.join(HERE, "latest.md")
SOAK_OUT_JSON = os.path.join(HERE, "soak.json")
CONFORMANCE_REPORT = os.path.join(PHASE3, "conformance", "reports", "last_run.json")
PROMPT_PARITY = os.path.join(EVAL_DIR, "prompt_parity.json")


def _utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ")


def _which(value: Optional[str]) -> Optional[str]:
    if not value:
        return None
    if os.path.sep in value or value.startswith("."):
        path = os.path.abspath(value)
        return path if os.path.exists(path) else None
    found = shutil.which(value)
    return os.path.abspath(found) if found else None


def _run_sampled(argv: List[str], cwd: str, timeout: float) -> Dict[str, Any]:
    """Run a command, sampling aggregate RSS of the process tree (KB)."""
    started = time.time()
    try:
        proc = subprocess.Popen(
            argv, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            universal_newlines=True, start_new_session=True)
    except OSError as exc:
        return {"returncode": -1, "stdout": "", "stderr": str(exc),
                "wall_ms": 0, "peak_rss_kb": None, "timed_out": False}
    peak_kb = 0
    timed_out = False
    while proc.poll() is None:
        if time.time() - started > timeout:
            timed_out = True
            try:
                os.killpg(os.getpgid(proc.pid), 9)
            except OSError:
                proc.kill()
            break
        rss = _tree_rss_kb(proc.pid)
        if rss is not None:
            peak_kb = max(peak_kb, rss)
        time.sleep(0.005)
    stdout, stderr = proc.communicate()
    wall_ms = int((time.time() - started) * 1000)
    return {
        "returncode": proc.returncode,
        "stdout": stdout or "",
        "stderr": stderr or "",
        "wall_ms": wall_ms,
        "peak_rss_kb": peak_kb or None,
        "timed_out": timed_out,
    }


def _tree_rss_kb(root_pid: int) -> Optional[int]:
    try:
        proc = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,rss="],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            universal_newlines=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    parent: Dict[int, int] = {}
    rss: Dict[int, int] = {}
    for line in proc.stdout.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        try:
            pid, ppid, kb = int(parts[0]), int(parts[1]), int(parts[2])
        except ValueError:
            continue
        parent[pid] = ppid
        rss[pid] = kb
    if root_pid not in rss:
        return None

    def is_descendant(pid: int) -> bool:
        seen = set()
        cur = pid
        while cur in parent and cur not in seen:
            seen.add(cur)
            cur = parent[cur]
            if cur == root_pid:
                return True
        return pid == root_pid

    total = sum(kb for pid, kb in rss.items() if is_descendant(pid))
    return total if total else None


def _stats(samples: List[float]) -> Optional[Dict[str, Any]]:
    if not samples:
        return None
    ordered = sorted(samples)
    p95_idx = min(len(ordered) - 1, max(0, math.ceil(0.95 * len(ordered)) - 1))
    return {
        "n": len(samples),
        "min": ordered[0],
        "median": statistics.median(ordered),
        "p95": ordered[p95_idx],
        "mean": sum(ordered) / len(ordered),
        "max": ordered[-1],
    }


def _children_maxrss_kb() -> Optional[int]:
    try:
        raw = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    except OSError:
        return None
    if raw <= 0:
        return None
    # macOS reports ru_maxrss in bytes; Linux reports kilobytes.
    if sys.platform == "darwin":
        return int(raw // 1024)
    return int(raw)


def _rss_drift_ratio(samples: List[int]) -> Optional[float]:
    if len(samples) < 4:
        return None
    q = max(1, len(samples) // 4)
    first_med = statistics.median(samples[:q])
    last_med = statistics.median(samples[-q:])
    if first_med <= 0:
        return None
    return round(float(last_med) / float(first_med), 4)


def _run_soak(host: str, node: str, python: str, runtimes: str,
              iterations: int, workdir: str) -> Dict[str, Any]:
    """Run sustained-load soak across JS execute, Python execute, and JS extract."""
    environment = {
        "host": host,
        "host_version": _version([host, "--version"], REPO),
        "node_version": _version([node, "--version"], REPO),
        "python_version": _version([python, "--version"], REPO),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
    }
    cases_out: Dict[str, Any] = {}
    total_runs = 0
    total_ok = 0
    total_failures = 0
    total_timeouts = 0
    high_water_kb: Optional[int] = None

    for name, kind, case_file in (
        ("execute_javascript", "execute", "measure_js_status.json"),
        ("execute_python", "execute", "measure_py_status.json"),
        ("extract_javascript", "extract", "extract_js.txt"),
    ):
        records: List[Dict[str, Any]] = []
        walls: List[float] = []
        rss_samples: List[int] = []
        ok_count = 0
        failure_count = 0
        timeout_count = 0
        case_path = os.path.join(CASES, case_file)

        for idx in range(1, iterations + 1):
            total_runs += 1
            if kind == "execute":
                result_path = os.path.join(workdir, "soak_%s_%d.json" % (name, idx))
                if os.path.exists(result_path):
                    os.unlink(result_path)
                out = _run_sampled(
                    [host, "run", "--input", case_path, "--output", result_path,
                     "--node", node, "--python", python, "--runtimes-dir", runtimes],
                    workdir, 60)
                ok = out["returncode"] == 0 and not out["timed_out"] and os.path.exists(result_path)
                if ok:
                    try:
                        doc = json.load(open(result_path, encoding="utf-8"))
                        ok = doc.get("status") == "ok"
                    except (OSError, ValueError):
                        ok = False
                if os.path.exists(result_path):
                    try:
                        os.unlink(result_path)
                    except OSError:
                        pass
            else:
                out = _run_sampled(
                    [host, "extract", "--language", "javascript", "--input", case_path],
                    workdir, 30)
                ok = out["returncode"] == 0 and not out["timed_out"]
                if ok:
                    try:
                        doc = json.loads(out["stdout"])
                        ok = bool(doc.get("method"))
                    except ValueError:
                        ok = False

            timed_out = bool(out["timed_out"])
            if timed_out:
                timeout_count += 1
                total_timeouts += 1
            if ok:
                ok_count += 1
                total_ok += 1
                walls.append(float(out["wall_ms"]))
            else:
                failure_count += 1
                total_failures += 1

            peak_kb = out["peak_rss_kb"]
            if isinstance(peak_kb, int) and peak_kb > 0:
                rss_samples.append(peak_kb)
                high_water_kb = peak_kb if high_water_kb is None else max(high_water_kb, peak_kb)

            records.append({
                "iteration": idx,
                "ok": ok,
                "timed_out": timed_out,
                "returncode": out["returncode"],
                "wall_ms": out["wall_ms"],
                "peak_rss_kb": peak_kb,
            })

        cases_out[name] = {
            "case_file": case_file,
            "iterations": iterations,
            "ok_count": ok_count,
            "failure_count": failure_count,
            "timeout_count": timeout_count,
            "wall_ms": _stats(walls),
            "peak_rss_kb": _stats([float(v) for v in rss_samples]),
            "rss_drift_ratio": _rss_drift_ratio(rss_samples),
            "per_iteration": records,
        }

    children_hwm = _children_maxrss_kb()
    if children_hwm is not None:
        high_water_kb = children_hwm if high_water_kb is None else max(high_water_kb, children_hwm)

    return {
        "environment": environment,
        "cases": cases_out,
        "totals": {
            "total_runs": total_runs,
            "total_ok": total_ok,
            "total_failures": total_failures,
            "total_timeouts": total_timeouts,
            "memory_high_water_kb": high_water_kb,
            "rusage_children_maxrss_kb": children_hwm,
        },
    }


def _version(argv: List[str], cwd: str) -> Dict[str, Any]:
    out = _run_sampled(argv, cwd, 30)
    text = (out["stdout"] or out["stderr"]).strip().splitlines()
    return {
        "argv": argv,
        "returncode": out["returncode"],
        "first_line": text[0] if text else "",
    }


def _read_json(path: str) -> Optional[Dict[str, Any]]:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return None


def _prompt_measurements() -> Dict[str, Any]:
    sys.path.insert(0, EVAL_DIR)
    try:
        import prompts  # type: ignore
        report = prompts.prompt_parity_report()
        return {
            "status": report["status"],
            "template_sha256": report["template"]["sha256"],
            "max_delta_tokens": max(
                (row["delta_tokens"] for row in report["rows"]), default=0),
            "primary_tasks": len(report["rows"]),
            "javascript_tokens_median": statistics.median(
                row["javascript"]["heuristic_tokens"] for row in report["rows"]),
            "python_tokens_median": statistics.median(
                row["python"]["heuristic_tokens"] for row in report["rows"]),
            "tokenizer": "ceil(chars/4) repo heuristic",
            "real_tokenizer_status": "UNAVAILABLE_NO_MODEL_TOKENIZER",
        }
    except Exception as exc:  # noqa: BLE001 - honest pending field
        return {"status": "UNAVAILABLE", "error": str(exc)}


def _conformance_summary() -> Dict[str, Any]:
    report = _read_json(CONFORMANCE_REPORT)
    if not report:
        return {"status": "PENDING", "detail": "no conformance report"}
    totals = report.get("totals") or {}
    security = report.get("security_audits") or {}
    green = (totals.get("passed") == 58 and totals.get("failed") == 0
             and totals.get("pending") == 0)
    return {
        "status": "COMPLETE",
        "green": green,
        "generated_at": report.get("generated_at"),
        "totals": totals,
        "security": {
            key: {"ok": value.get("ok"),
                  "status": value.get("status")}
            for key, value in security.items() if isinstance(value, dict)
        },
        "node_permission_network_informational": (
            (security.get("node_permission_probe") or {}).get(
                "network_informational")),
    }


def _memory_probe(host: str, node: str, python: str, runtimes: str,
                  workdir: str, language: str) -> Dict[str, Any]:
    """Long-enough invocation to sample aggregate runner-tree RSS reliably."""
    if language == "javascript":
        source = ('await k.status();\n'
                  'const t = Date.now();\n'
                  'while (Date.now() - t < 250) {}\n'
                  'console.log("mem");')
    else:
        source = ('k.status()\n'
                  'for i in range(5000000):\n'
                  '    pass\n'
                  'print("mem")')
    doc = {
        "schema_version": "gkh-codemode-input/1.0",
        "id": "measure_mem_%s" % ("js" if language == "javascript" else "py"),
        "language": language,
        "workspace": {"name": "ws"},
        "session": {"session_id": "measure-mem-%s" % language},
        "limits": {},
        "steps": [{"kind": "execute", "source": source}],
    }
    in_path = os.path.join(workdir, "mem_%s.json" % language)
    out_path = os.path.join(workdir, "mem_%s_result.json" % language)
    with open(in_path, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    out = _run_sampled(
        [host, "run", "--input", in_path, "--output", out_path,
         "--node", node, "--python", python, "--runtimes-dir", runtimes],
        workdir, 60)
    ok = out["returncode"] == 0 and os.path.exists(out_path)
    if ok:
        try:
            result = json.load(open(out_path, encoding="utf-8"))
            ok = result.get("status") == "ok"
        except (OSError, ValueError):
            ok = False
    return {
        "ok": ok,
        "wall_ms": out["wall_ms"],
        "peak_rss_kb": out["peak_rss_kb"],
        "stderr_tail": out["stderr"][-400:] if not ok else "",
    }


def _measure_host(host: str, node: str, python: str, runtimes: str,
                  repeats: int, workdir: str) -> Dict[str, Any]:
    environment = {
        "host": host,
        "host_version": _version([host, "--version"], REPO),
        "node_version": _version([node, "--version"], REPO),
        "python_version": _version([python, "--version"], REPO),
    }
    startup_samples = []
    startup_rss = []
    for _ in range(repeats):
        out = _run_sampled([host, "--version"], REPO, 30)
        if out["returncode"] == 0:
            startup_samples.append(out["wall_ms"])
            if out["peak_rss_kb"]:
                startup_rss.append(out["peak_rss_kb"])
    per_language: Dict[str, Any] = {}
    for language, case in (
            ("javascript", "measure_js_status.json"),
            ("python", "measure_py_status.json")):
        walls = []
        rss = []
        observations = []
        output_bytes = []
        k_calls = []
        failures = []
        for _ in range(repeats):
            result_path = os.path.join(workdir, "result.json")
            if os.path.exists(result_path):
                os.unlink(result_path)
            out = _run_sampled(
                [host, "run", "--input", os.path.join(CASES, case),
                 "--output", result_path, "--node", node,
                 "--python", python, "--runtimes-dir", runtimes],
                workdir, 60)
            if out["returncode"] != 0 or not os.path.exists(result_path):
                failures.append("exit=%r stderr=%r"
                                % (out["returncode"], out["stderr"][-500:]))
                continue
            try:
                result = json.load(open(result_path, encoding="utf-8"))
            except (OSError, ValueError) as exc:
                failures.append("result parse: %s" % exc)
                continue
            walls.append(out["wall_ms"])
            if out["peak_rss_kb"]:
                rss.append(out["peak_rss_kb"])
            totals = result.get("totals") or {}
            observations.append(totals.get("observation_token_estimate"))
            output_bytes.append(totals.get("output_bytes"))
            k_calls.append(totals.get("k_calls"))
        memory = _memory_probe(host, node, python, runtimes, workdir, language)
        if not memory.get("ok"):
            failures.append("memory probe failed: %r"
                            % memory.get("stderr_tail"))
        per_language[language] = {
            "wall_ms": _stats(walls),
            "peak_rss_kb": _stats(rss),
            "peak_rss_mb": _stats([v / 1024.0 for v in rss]),
            "memory_probe": memory,
            "memory_probe_peak_rss_kb": _stats(
                [memory["peak_rss_kb"]] if memory.get("peak_rss_kb") else []),
            "memory_probe_peak_rss_mb": _stats(
                [memory["peak_rss_kb"] / 1024.0]
                if memory.get("peak_rss_kb") else []),
            "observation_token_estimate": _stats(
                [v for v in observations if isinstance(v, (int, float))]),
            "output_bytes": _stats(
                [v for v in output_bytes if isinstance(v, (int, float))]),
            "k_calls": _stats([v for v in k_calls if isinstance(v, (int, float))]),
            "repeats": repeats,
            "failures": failures,
        }
    extract_walls = []
    extract_methods = []
    for _ in range(repeats):
        out = _run_sampled(
            [host, "extract", "--language", "javascript",
             "--input", os.path.join(CASES, "extract_js.txt")],
            workdir, 30)
        if out["returncode"] == 0:
            try:
                doc = json.loads(out["stdout"])
                extract_methods.append(doc.get("method"))
                extract_walls.append(out["wall_ms"])
            except ValueError:
                pass
    return {
        "versions": environment,
        "startup_ms": _stats(startup_samples),
        "startup_peak_rss_kb": _stats(startup_rss),
        "per_language": per_language,
        "extraction": {
            "wall_ms": _stats(extract_walls),
            "methods": extract_methods,
            "repeats": repeats,
        },
    }


def _md(report: Dict[str, Any]) -> str:
    lines = ["# Phase 3 measurements", ""]
    lines.append("Generated: %s" % report["generated_at"])
    lines.append("")
    lines.append("Status: **%s**" % report["status"])
    if report.get("pending_fields"):
        lines.append("Pending: %s" % ", ".join(report["pending_fields"]))
    lines.append("")
    env = report.get("environment") or {}
    if env:
        lines.append("## Environment")
        lines.append("")
        for key in ("host", "node", "python", "runtimes_dir"):
            if key in env:
                lines.append("- %s: `%s`" % (key, env.get(key)))
        if env.get("host_version"):
            lines.append("- host version: `%s`" % env["host_version"].get(
                "first_line"))
        if env.get("node_version"):
            lines.append("- node: `%s`" % env["node_version"].get("first_line"))
        if env.get("python_version"):
            lines.append("- python: `%s`" % env["python_version"].get(
                "first_line"))
        lines.append("")
    if report.get("startup_ms"):
        lines.append("## Startup")
        lines.append("")
        st = report["startup_ms"]
        lines.append("- `host --version` wall ms: min %.1f / median %.1f / max %.1f"
                     % (st["min"], st["median"], st["max"]))
        rss = report.get("startup_peak_rss_kb")
        if rss:
            lines.append("- peak RSS KB: median %.1f" % rss["median"])
        lines.append("")
    if report.get("per_language"):
        lines.append("## Per-language invoke latency / RSS")
        lines.append("")
        lines.append("| language | wall ms median | peak RSS MB median | observation tokens | output bytes |")
        lines.append("| :--- | ---: | ---: | ---: | ---: |")
        for lang, data in report["per_language"].items():
            wall = data.get("wall_ms") or {}
            rss = data.get("memory_probe_peak_rss_mb") or data.get("peak_rss_mb") or {}
            obs = data.get("observation_token_estimate") or {}
            out = data.get("output_bytes") or {}
            lines.append("| %s | %s | %s | %s | %s |" % (
                lang,
                ("%.1f" % wall["median"]) if wall else "pending",
                ("%.1f" % rss["median"]) if rss else "pending",
                obs.get("median", "pending"), out.get("median", "pending")))
        lines.append("")
    if report.get("extraction"):
        ext = report["extraction"]
        wall = ext.get("wall_ms")
        lines.append("## Extraction CLI overhead")
        lines.append("")
        lines.append("- wall ms median: %s" % (
            ("%.1f" % wall["median"]) if wall else "pending"))
        lines.append("- methods: %r" % ext.get("methods"))
        lines.append("")
    if report.get("prompts"):
        lines.append("## Prompt sizes/token parity")
        lines.append("")
        lines.append("```json")
        lines.append(json.dumps(report["prompts"], indent=2, sort_keys=True))
        lines.append("```")
        lines.append("")
    if report.get("conformance"):
        lines.append("## Conformance/security")
        lines.append("")
        lines.append("```json")
        lines.append(json.dumps(report["conformance"], indent=2, sort_keys=True))
        lines.append("```")
        lines.append("")
    lines.append("## Commands")
    lines.append("")
    for command in report.get("commands", []):
        lines.append("- `%s`" % command)
    lines.append("")
    return "\n".join(lines)


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", default=REPO)
    parser.add_argument("--host", default=None)
    parser.add_argument("--node", default=os.environ.get("GKH_NODE", "node"))
    parser.add_argument("--python", default=os.environ.get(
        "GKH_PYTHON", "grounded-kernel/.venv/bin/python"))
    parser.add_argument("--runtimes-dir", default=None)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--build", action="store_true")
    parser.add_argument("--soak", action="store_true",
                        help="Run sustained-load soak mode and write soak.json")
    parser.add_argument("--soak-iterations", type=int, default=20,
                        help="Iterations per case in --soak mode (default: 20)")
    parser.add_argument("--soak-out", default=SOAK_OUT_JSON,
                        help="Output JSON path for --soak mode")
    args = parser.parse_args(argv)
    repo = os.path.abspath(args.repo_root)
    host_dir = os.path.join(repo, "phase3", "host-rs")
    host = os.path.abspath(args.host) if args.host else os.path.join(
        host_dir, "target", "debug", "gkh-code-mode-host")
    node = _which(args.node)
    python = _which(args.python if os.path.isabs(args.python)
                    else os.path.join(repo, args.python))
    runtimes = os.path.abspath(
        args.runtimes_dir or os.path.join(repo, "phase3", "runtimes"))
    commands = [
        "cargo build --locked --offline (optional --build)",
        "%s --version" % host,
        "%s run --input phase3/measurements/cases/measure_{js,py}_status.json ..." % host,
        "%s extract --language javascript --input "
        "phase3/measurements/cases/extract_js.txt" % host,
    ]
    if args.build and os.path.isdir(host_dir):
        subprocess.run(["cargo", "build", "--locked", "--offline"],
                       cwd=host_dir)
    pending: List[str] = []
    if not os.path.exists(host):
        pending.append("host_binary")
    if not node:
        pending.append("node")
    if not python:
        pending.append("python")
    if not (os.path.isdir(runtimes)
            and os.path.exists(os.path.join(runtimes, "js_runner.js"))
            and os.path.exists(os.path.join(runtimes, "python_runner.py"))):
        pending.append("runtimes")
    if args.soak:
        soak_iters = max(1, args.soak_iterations)
        soak_out = os.path.abspath(args.soak_out)
        soak_report: Dict[str, Any] = {
            "schema_version": "gkh-phase3-soak/1.0",
            "generated_at": _utc(),
            "status": "PENDING" if pending else "COMPLETE",
            "pending_fields": list(pending),
            "iterations": soak_iters,
            "environment": {
                "host": host if os.path.exists(host) else None,
                "node": node,
                "python": python,
                "runtimes_dir": runtimes,
            },
            "cases": None,
            "totals": None,
            "note": (
                "No LLM/network calls. Raw wall_ms varies by hardware; "
                "stability invariants are total_failures == 0, total_timeouts == 0, "
                "and bounded memory high-water / RSS drift across iterations."
            ),
        }
        work = tempfile.mkdtemp(prefix="phase3-soak-", dir=HERE)
        try:
            if not pending:
                measured = _run_soak(host, node, python, runtimes, soak_iters, work)
                soak_report["environment"].update(measured["environment"])
                soak_report["cases"] = measured["cases"]
                soak_report["totals"] = measured["totals"]
                if (measured["totals"]["total_failures"] > 0
                        or measured["totals"]["total_timeouts"] > 0):
                    soak_report["status"] = "FAILED"
        finally:
            shutil.rmtree(work, ignore_errors=True)
        os.makedirs(os.path.dirname(soak_out) or ".", exist_ok=True)
        with open(soak_out, "w", encoding="utf-8") as fh:
            json.dump(soak_report, fh, indent=2, sort_keys=True)
            fh.write("\n")
        print("soak: %s (iterations=%d) -> %s" % (
            soak_report["status"], soak_iters, soak_out))
        if soak_report.get("totals"):
            t = soak_report["totals"]
            print("soak totals: ok=%d/%d failures=%d timeouts=%d hwm_kb=%s" % (
                t["total_ok"], t["total_runs"], t["total_failures"],
                t["total_timeouts"], t["memory_high_water_kb"]))
        if pending:
            print("pending: %s" % ", ".join(pending), file=sys.stderr)
            return 2
        if soak_report["status"] != "COMPLETE":
            return 1
        return 0

    prompts_doc = _prompt_measurements()
    report: Dict[str, Any] = {
        "schema_version": "gkh-phase3-measurements/1.0",
        "generated_at": _utc(),
        "status": "PENDING" if pending else "COMPLETE",
        "pending_fields": list(pending),
        "environment": {
            "host": host if os.path.exists(host) else None,
            "node": node,
            "python": python,
            "runtimes_dir": runtimes,
        },
        "startup_ms": None,
        "startup_peak_rss_kb": None,
        "per_language": None,
        "extraction": None,
        "prompts": prompts_doc,
        "conformance": _conformance_summary(),
        "commands": commands,
        "note": ("No LLM/network calls. Values are measured from real host "
                 "processes; null/pending fields are never fabricated."),
    }
    work = tempfile.mkdtemp(prefix="phase3-measure-", dir=HERE)
    try:
        if not pending:
            measured = _measure_host(host, node, python, runtimes,
                                     max(1, args.repeats), work)
            versions = measured.pop("versions", {})
            report.update(measured)
            report["environment"].update({k: v for k, v in versions.items()
                                          if k != "host"})
            # A failed measurement is pending, not a fabricated pass.
            failures = []
            for lang, data in (report.get("per_language") or {}).items():
                if data.get("failures"):
                    failures.append("%s: %s" % (lang, data["failures"]))
            if failures:
                report["status"] = "PARTIAL"
                report["pending_fields"] = ["measurement_failures"]
                report["measurement_failures"] = failures
            if (report.get("conformance", {}).get("status") != "COMPLETE"
                    or not report.get("conformance", {}).get("green")):
                report["status"] = "PARTIAL"
                report["pending_fields"].append("conformance_green")
    finally:
        shutil.rmtree(work, ignore_errors=True)
    with open(OUT_JSON, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2, sort_keys=True)
        fh.write("\n")
    with open(OUT_MD, "w", encoding="utf-8") as fh:
        fh.write(_md(report) + "\n")
    print("measurements: %s -> %s" % (report["status"], OUT_JSON))
    if report.get("startup_ms"):
        print("startup median %.1fms" % report["startup_ms"]["median"])
    for lang, data in (report.get("per_language") or {}).items():
        wall = data.get("wall_ms")
        if wall:
            print("%s median wall %.1fms" % (lang, wall["median"]))
    if pending:
        print("pending: %s" % ", ".join(pending), file=sys.stderr)
        return 2
    if report.get("measurement_failures"):
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
