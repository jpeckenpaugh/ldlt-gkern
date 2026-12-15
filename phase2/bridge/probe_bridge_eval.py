#!/usr/bin/env python3
"""Measure sidecar vs direct/embedded-CPython bridge options for EVAL.md.

Run from the repo root with the system python3:
    python3 phase2/bridge/probe_bridge_eval.py \
        --json-out phase2/bridge/eval_measurements.json

Uses the real plugin_host.py sidecar and real grounded_kernel plugins; the
test host driver executes host.exec commands itself in isolated temp dirs.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
TESTS = HERE / "tests"
sys.path.insert(0, str(TESTS))

from bridge_testlib import (  # noqa: E402
    ORACLE_SRC,
    PLUGIN_HOST,
    REPO_ROOT,
    VENV_PYTHON,
    Sidecar,
    TempSession,
)


def run_capture(argv, env=None, cwd=None, timeout=30):
    return subprocess.run(
        argv,
        env=env,
        cwd=str(cwd) if cwd else None,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


def stats_ms(runs):
    return {
        "runs": [round(x, 3) for x in runs],
        "median": round(statistics.median(runs), 3),
        "min": round(min(runs), 3),
        "max": round(max(runs), 3),
        "mean": round(statistics.mean(runs), 3),
        "stdev": round(statistics.stdev(runs), 3) if len(runs) > 1 else 0.0,
    }


def rss_kb(pid):
    out = run_capture(["ps", "-o", "rss=", "-p", str(pid)])
    text = out.stdout.strip()
    if not text:
        return None
    try:
        return int(text.splitlines()[0].strip())
    except ValueError:
        return None


def host_info(temp):
    info = {
        "os": platform.platform(),
        "arch": platform.machine(),
        "cpu": None,
        "rustc": None,
        "cargo": None,
        "python": None,
        "venv_python": str(VENV_PYTHON),
        "libpython": None,
        "sqlite": None,
        "git": None,
    }
    if sys.platform == "darwin":
        res = run_capture(["sysctl", "-n", "machdep.cpu.brand_string"])
        if res.returncode == 0:
            info["cpu"] = res.stdout.strip()
    else:
        res = run_capture(["sh", "-c", "grep -m1 'model name' /proc/cpuinfo"])
        if res.returncode == 0:
            info["cpu"] = res.stdout.split(":", 1)[-1].strip()
    for key, argv in (
        ("rustc", ["rustc", "--version"]),
        ("cargo", ["cargo", "--version"]),
        ("git", ["git", "--version"]),
    ):
        res = run_capture(argv)
        info[key] = res.stdout.strip() if res.returncode == 0 else None
    env = dict(temp.session_env)
    res = run_capture(
        [
            str(VENV_PYTHON),
            "-c",
            "import sys, sysconfig, sqlite3;"
            "print(sys.version.split()[0]);"
            "print(sysconfig.get_config_var('LIBDIR'));"
            "print(sysconfig.get_config_var('LDLIBRARY'));"
            "print(sqlite3.sqlite_version)",
        ],
        env=env,
        cwd=temp.ws,
    )
    if res.returncode == 0:
        lines = res.stdout.strip().splitlines()
        if len(lines) >= 4:
            info["python"] = lines[0]
            libpath = Path(lines[1]) / lines[2]
            info["libpython"] = str(libpath) if libpath.exists() else None
            info["sqlite"] = lines[3]
    return info


def make_fixture():
    temp = TempSession(prefix="gkh-bridge-eval-")
    temp.write_file("tracked.txt", "hello\n")
    temp.init_git_repo(branch="main", commit_message="initial commit")
    temp.write_file("tracked.txt", "hello\nworld\n")
    temp.git_commit("second commit")
    return temp, temp.session(temp.git_head())


def measure_sidecar(temp, session):
    # Cold start: spawn -> manifest(gitops) loaded, 10 fresh processes.
    cold_runs = []
    for _ in range(10):
        t0 = time.perf_counter()
        sidecar = Sidecar(temp, session=session)
        try:
            msg = sidecar.manifest("gitops")
            t1 = time.perf_counter()
            if msg.get("result", {}).get("status") != "loaded":
                raise RuntimeError(f"cold manifest failed: {msg!r}")
            cold_runs.append((t1 - t0) * 1000.0)
        finally:
            sidecar.close()

    # Direct baseline: fresh oracle venv process importing gitops + manifest().
    direct_cmd = (
        "import grounded_kernel.plugins.gitops as m; m.manifest()"
    )
    direct_runs = []
    bare_runs = []
    for _ in range(10):
        t0 = time.perf_counter()
        res = run_capture(
            [str(VENV_PYTHON), "-c", direct_cmd],
            env=temp.sidecar_env,
            cwd=temp.ws,
        )
        t1 = time.perf_counter()
        if res.returncode != 0:
            raise RuntimeError(f"direct baseline failed: {res.stderr}")
        direct_runs.append((t1 - t0) * 1000.0)

        t0 = time.perf_counter()
        res = run_capture(
            [str(VENV_PYTHON), "-c", "pass"], env=temp.sidecar_env, cwd=temp.ws
        )
        t1 = time.perf_counter()
        if res.returncode != 0:
            raise RuntimeError(f"bare python failed: {res.stderr}")
        bare_runs.append((t1 - t0) * 1000.0)

    # Warm invokes + payload bytes + RSS.
    sidecar = Sidecar(temp, session=session)
    rss_samples = []
    try:
        assert sidecar.manifest("gitops")["result"]["status"] == "loaded"

        def snapshot_and_invoke(plugin, verb, args, budget):
            in_before = len(sidecar.raw_stdin_frames)
            out_before = len(sidecar.raw_stdout_frames)
            t0 = time.perf_counter()
            msg = sidecar.invoke(plugin, verb, args, budget=budget)
            t1 = time.perf_counter()
            frames_in = sidecar.raw_stdin_frames[in_before:]
            frames_out = sidecar.raw_stdout_frames[out_before:]
            return msg, (t1 - t0) * 1000.0, frames_in, frames_out

        warm_runs = []
        receipt_durations = []
        first_invoke_bytes = None
        for i in range(50):
            msg, elapsed_ms, frames_in, frames_out = snapshot_and_invoke(
                "gitops", "git_log", {"path": ".", "limit": 3}, 400
            )
            result = msg["result"]
            if result["kind"] != "response":
                raise RuntimeError(f"warm invoke failed: {msg!r}")
            warm_runs.append(elapsed_ms)
            receipt_durations.append(result["receipts"][0]["duration_ms"])
            if i == 0:
                invoke_req = json.loads(frames_in[0].decode("ascii"))
                callback_req = json.loads(frames_out[0].decode("ascii"))
                callback_resp = json.loads(frames_in[1].decode("ascii"))
                invoke_resp = json.loads(frames_out[1].decode("ascii"))
                assert invoke_req["method"] == "invoke"
                assert callback_req["method"] == "host.exec"
                assert "result" in callback_resp
                assert "result" in invoke_resp
                first_invoke_bytes = {
                    "invoke_git_log_req": len(frames_in[0]),
                    "host_exec_req": len(frames_out[0]),
                    "host_exec_resp": len(frames_in[1]),
                    "invoke_git_log_resp": len(frames_out[1]),
                }
            rss = rss_kb(sidecar.proc.pid)
            if rss is not None:
                rss_samples.append(rss)

        ci_msg, _, ci_frames_in, ci_frames_out = snapshot_and_invoke(
            "ci",
            "ci",
            {"verify_cmd": "printf 'Ran 1 test in 0.005s\\n\\nOK\\n'"},
            600,
        )
        if ci_msg["result"]["kind"] != "response":
            raise RuntimeError(f"ci invoke failed: {ci_msg!r}")
        ci_bytes = {
            "invoke_ci_req": len(ci_frames_in[0]),
            "host_exec_req": len(ci_frames_out[0]),
            "host_exec_resp": len(ci_frames_in[1]),
            "invoke_ci_resp": len(ci_frames_out[1]),
        }

        listing_msg = sidecar.list_plugins()
        listing = listing_msg["result"]["listing"]
        listing_payload = {"plugins": listing, "count": len(listing)}
        listing_default_json = json.dumps(listing_payload, default=str)
        listing_token_estimate = len(listing_default_json) // 4

        manifest_estimates = {}
        manifest_status = {}
        all_names = sorted(listing.keys())
        for name in all_names:
            m = sidecar.manifest(name)
            res = m.get("result", {})
            manifest_status[name] = res.get("status")
            discovery_payload = {
                "plugin": name,
                "manifest": res.get("manifest"),
                "verbs": res.get("verbs"),
            }
            estimate = len(json.dumps(discovery_payload, default=str)) // 4
            manifest_estimates[name] = estimate
        selected_three = sum(
            manifest_estimates[n] for n in ("gitops", "repomap", "ci")
        )
        all13 = sum(manifest_estimates.values())
        # Manifest wire bytes for gitops (request and response).
        in_before = len(sidecar.raw_stdin_frames)
        out_before = len(sidecar.raw_stdout_frames)
        sidecar.manifest("gitops")
        manifest_wire = {
            "manifest_gitops_req": len(sidecar.raw_stdin_frames[in_before]),
            "manifest_gitops_resp": len(sidecar.raw_stdout_frames[out_before]),
        }
    finally:
        sidecar.close()

    warm_runs_sorted = sorted(warm_runs)
    p95 = warm_runs_sorted[int(0.95 * (len(warm_runs_sorted) - 1))]
    receipt_sum = sum(receipt_durations)
    wall_sum = sum(warm_runs)
    return {
        "cold_start_ms": stats_ms(cold_runs),
        "direct_baseline_ms": stats_ms(direct_runs),
        "bare_python_startup_ms": stats_ms(bare_runs),
        "warm_invoke_git_log_ms": {
            "runs": [round(x, 3) for x in warm_runs],
            "median": round(statistics.median(warm_runs), 3),
            "min": round(min(warm_runs), 3),
            "max": round(max(warm_runs), 3),
            "p95": round(p95, 3),
            "per_call_avg": round(statistics.mean(warm_runs), 3),
            "total_50": round(wall_sum, 3),
            "receipt_duration_avg": round(statistics.mean(receipt_durations), 3),
            "receipt_duration_total": receipt_sum,
            "per_call_excluding_command_duration_avg": round(
                statistics.mean(
                    [w - r for w, r in zip(warm_runs, receipt_durations)]
                ),
                3,
            ),
        },
        "payload_bytes": {
            **manifest_wire,
            **first_invoke_bytes,
            **ci_bytes,
        },
        "rss_mb": {
            "sidecar_median_sampled": round(
                statistics.median(rss_samples) / 1024.0, 2
            )
            if rss_samples
            else None,
            "sidecar_max_sampled": round(max(rss_samples) / 1024.0, 2)
            if rss_samples
            else None,
            "rust_core": None,
            "note": "ps -o rss= sampled after each of 50 warm invokes; "
            "Rust core RSS not measured here (core-rs owned by another implementer).",
        },
        "listing_token_estimate": listing_token_estimate,
        "listing_default_json_bytes": len(listing_default_json.encode("utf-8")),
        "manifest_token_estimates": {
            "gitops": manifest_estimates["gitops"],
            "repomap": manifest_estimates["repomap"],
            "ci": manifest_estimates["ci"],
            "selected_three": selected_three,
            "all13": all13,
            "all_plugins": manifest_estimates,
            "all13_statuses": manifest_status,
        },
    }


def measure_failures(temp, session):
    # Malformed incoming frame -> -32700, process remains usable.
    sidecar = Sidecar(temp, session=session)
    try:
        sidecar.write_raw("{broken json\n")
        msg = sidecar.read_message()
        parse_code = msg.get("error", {}).get("code")
        still_alive = sidecar.list_plugins()["result"]["count"] == 13
    finally:
        sidecar.close()
    malformed = (
        f"JSON-RPC parse error {parse_code}; sidecar stayed alive={still_alive}"
    )

    # Oversized frame -> sidecar exits nonzero with protocol diagnostic.
    sidecar = Sidecar(temp, session=session)
    try:
        oversized = (
            b'{"jsonrpc":"2.0","id":"h1","method":"list_plugins","params":{}}'
            + (b" " * (16 * 1024 * 1024))
            + b"\n"
        )
        try:
            sidecar.proc.stdin.write(oversized)
            sidecar.proc.stdin.flush()
        except (BrokenPipeError, OSError):
            pass
        rc = sidecar.proc.wait(timeout=10)
        tail = sidecar.stderr_tail()
    finally:
        sidecar.close()
    frame_over = f"sidecar exit={rc}; stderr_tail={tail!r}"

    # Kill sidecar mid-invoke while host.exec callback is in flight.
    sidecar = Sidecar(temp, session=session)
    try:
        sidecar.manifest("gitops")
        sidecar.send_request_raw(
            "invoke",
            {
                "plugin": "gitops",
                "verb": "git_status",
                "verb_name": "gitops.git_status",
                "args": {"path": "."},
                "budget": 400,
                "session": session,
            },
        )
        callback = sidecar.read_message(timeout=10)
        saw_callback = callback.get("method") == "host.exec"
        rc = sidecar.kill()
        eof = False
        try:
            sidecar.read_message(timeout=2)
        except EOFError:
            eof = True
    finally:
        sidecar.close()
    kill_status = (
        f"host saw host.exec callback={saw_callback}; SIGKILL rc={rc}; "
        f"stdout EOF={eof}; host would quarantine with "
        "'plugin host protocol error: ...' (Rust tests own authoritative mapping)"
    )
    return {
        "malformed_json": malformed,
        "frame_over_limit": frame_over,
        "kill_mid_invoke": kill_status,
    }


def measure_embedded(temp, info):
    result = {
        "attempted": True,
        "libpython_path": info.get("libpython"),
        "compiler": None,
        "compile_ok": False,
        "runs": [],
        "init_ms": None,
        "import_gitops_ms": None,
        "invoke_ms": None,
        "finalize_ms": None,
        "total_ms": None,
        "maxrss_mb": None,
        "error": None,
        "notes": "",
        "packaging_blockers": [
            "libpython shared library path/name differs by OS and Python install (uv/Homebrew/venv); not a stable system dependency",
            "embedded interpreter needs PYTHONHOME/stdlib + venv site-packages discovery or a shim path setup",
            "no PyO3 crate cached offline; raw C-API FFI requires manual refcounts, GIL, exception marshalling and ordered dict conversion",
            "single-process Python faults/SystemExit cannot be contained; timeout interruption needs unsafe signal/subinterpreter work",
        ],
        "isolation_risks": [
            "plugin segfault/abort or sys.exit kills or corrupts the Rust core process",
            "GIL and signal-based deadlines conflict with Rust timeout/process-group handling",
            "CPython global state and sys.modules mutation persist in the core process; quarantine reload semantics need explicit cleanup",
        ],
    }
    libpython = info.get("libpython")
    if not libpython or not Path(libpython).exists():
        result["error"] = "libpython3.15 shared library not found"
        return result
    compiler = shutil.which("clang") or shutil.which("cc")
    if not compiler:
        result["error"] = "no C compiler found"
        return result
    result["compiler"] = compiler
    cd = Path(tempfile.mkdtemp(prefix="gkh-embed-probe-"))
    try:
        binary = cd / "probe_embed"
        compile_cmd = [
            compiler,
            "-O2",
            "-o",
            str(binary),
            str(HERE / "probe_embed.c"),
            "-ldl",
        ]
        comp = run_capture(compile_cmd, timeout=60)
        if comp.returncode != 0:
            result["error"] = (
                f"compile failed ({comp.returncode}): {comp.stderr.strip()[:1000]}"
            )
            return result
        result["compile_ok"] = True
        env = dict(temp.session_env)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["PYTHONHASHSEED"] = "0"
        # Give embedded CPython the real uv stdlib prefix, not the venv shim.
        base_prefix = None
        res = run_capture(
            [
                str(VENV_PYTHON),
                "-c",
                "import sys; print(sys.base_prefix)",
            ],
            env=temp.sidecar_env,
            cwd=temp.ws,
        )
        if res.returncode == 0:
            base_prefix = res.stdout.strip()
        if base_prefix:
            env["PYTHONHOME"] = base_prefix
        runs = []
        for _ in range(10):
            proc = run_capture(
                [str(binary), libpython, str(ORACLE_SRC)],
                env=env,
                cwd=temp.ws,
                timeout=60,
            )
            if proc.returncode != 0:
                result["error"] = (
                    f"probe failed rc={proc.returncode}: "
                    f"{proc.stderr.strip()[:1000]}"
                )
                break
            values = {}
            for line in proc.stdout.splitlines():
                if line.startswith("manifest="):
                    values["manifest"] = line.split("=", 1)[1]
                elif line.startswith("raise_return="):
                    parts = line.split()
                    for part in parts:
                        if "=" in part:
                            key, value = part.split("=", 1)
                            values[key] = value
                elif "=" in line:
                    key, value = line.split("=", 1)
                    values[key] = value
            runs.append(values)
            result["runs"].append(values)
        if runs:
            def med(key):
                vals = [
                    float(r[key]) for r in runs if key in r and r[key] != ""
                ]
                return round(statistics.median(vals), 3) if vals else None

            result["init_ms"] = med("init_ms")
            result["path_setup_ms"] = med("path_setup_ms")
            result["import_gitops_ms"] = med("import_gitops_ms")
            result["invoke_ms"] = med("invoke_manifest_ms")
            result["get_manifest_attr_ms"] = med("get_manifest_attr_ms")
            result["finalize_ms"] = med("finalize_ms")
            result["total_ms"] = med("total_ms")
            rss_vals = [
                float(r["maxrss_kb"])
                for r in runs
                if "maxrss_kb" in r and r["maxrss_kb"]
            ]
            if rss_vals:
                median_rss = statistics.median(rss_vals)
                # macOS getrusage(RUSAGE_SELF).ru_maxrss is bytes; Linux is KiB.
                if sys.platform == "darwin":
                    result["maxrss_mb"] = round(median_rss / (1024.0 * 1024.0), 2)
                else:
                    result["maxrss_mb"] = round(median_rss / 1024.0, 2)
            else:
                result["maxrss_mb"] = None
            first = runs[0]
            result["manifest"] = first.get("manifest")
            result["exception_injection"] = (
                f"raise_return={first.get('raise_return')} "
                f"had_error={first.get('had_error')} "
                f"usable_after_clear={first.get('usable_after_clear')}"
            )
            result["finalize_rc"] = first.get("finalize_rc")
            result["notes"] = (
                "dlopen(libpython3.15.dylib) + raw C-API dlsym: Py_InitializeEx(0), "
                "sys.path insert, PyImport_ImportModule(real gitops), "
                "manifest() via PyObject_CallObject; timing is C clock_gettime "
                "MONOTONIC inside the probe process; init_ms includes interpreter "
                "creation only (PYTHONHOME set to uv base prefix; path setup "
                "separate). invoke_ms is manifest() call only (no ctx.run verb). "
                "Exception probe: PyRun_SimpleString raised RuntimeError, "
                "PyErr_Occurred/PyErr_Clear, subsequent manifest() call; "
                "KeyboardInterrupt/SystemExit/fatal crashes were not injected "
                "in-process because they cannot be safely contained there."
            )
        return result
    finally:
        shutil.rmtree(cd, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--json-out",
        default=str(HERE / "eval_measurements.json"),
    )
    parser.add_argument("--skip-embedded", action="store_true")
    args = parser.parse_args()

    temp, session = make_fixture()
    try:
        info = host_info(temp)
        sidecar = measure_sidecar(temp, session)
        failures = measure_failures(temp, session)
        embedded = (
            {"attempted": False, "notes": "skipped with --skip-embedded"}
            if args.skip_embedded
            else measure_embedded(temp, info)
        )
    finally:
        temp.cleanup()

    sidecar["failure_injection"] = failures
    measurements = {
        "host": info,
        "sidecar": sidecar,
        "embedded_probe": embedded,
        "decision": {
            "chosen": "sidecar",
            "rationale": [
                "Uses real unmodified grounded_kernel package with exact CommandReceipt/KernelError types and PluginHandle load/validation semantics.",
                "Process isolation contains plugin exceptions, sys.exit, crashes and timeouts; Rust core can kill the sidecar process group and quarantine honestly.",
                "No libpython linkage, PyO3 dependency, or hand-written CPython C-API marshalling; builds offline with only the venv interpreter path and grounded-kernel/src.",
                "Cold start and warm per-invoke overhead measured below are small relative to real git/ci command execution for Phase 2 scenarios.",
            ],
            "revisit_if": [
                "sidecar per-invoke protocol overhead dominates realistic sessions (e.g. p95 overhead exceeds a few ms or becomes a significant share of short commands)",
                "packaging requires a single self-contained binary without an external venv/python",
                "sidecar process isolation causes unacceptable startup/lifecycle cost outside G2 scenarios",
            ],
        },
        "measurement_notes": {
            "host_driver": "Test host driver (phase2/bridge/tests/bridge_testlib.py) "
            "spawns real plugin_host.py, executes host.exec itself with real git/bash "
            "in an isolated temp workspace/HOME, enforces allowlist/cwd/timeout policy, "
            "and seals receipts; no Rust core process is involved in these numbers.",
            "cold_start": "10 fresh sidecars; wall clock from before Popen to manifest(gitops) loaded response.",
            "direct_baseline": "10 fresh oracle venv python -c 'import grounded_kernel.plugins.gitops as m; m.manifest()' processes.",
            "warm_invoke": "50 sequential gitops.git_log invokes in one sidecar session on a 2-commit temp repo.",
            "rss": "ps -o rss= -p <sidecar pid> sampled after each of 50 warm invokes; peak sampled value reported (KB/1024 -> MB).",
            "token_estimate": "len(json.dumps(payload, default=str)) // 4 (Python default separators, ensure_ascii=True). Listing payload is {'plugins': listing, 'count': 13}; per-plugin manifest payload is {'plugin': name, 'manifest': ..., 'verbs': ...}.",
            "build_profile": "Python 3.15 venv interpreter; no Rust core build involved (Rust core owned by another implementer; not measured here).",
        },
    }
    out_path = Path(args.json_out)
    out_path.write_text(
        json.dumps(measurements, indent=2, ensure_ascii=True) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(measurements, indent=2, ensure_ascii=True))


if __name__ == "__main__":
    main()
