#!/usr/bin/env python3
"""Phase 1 overhead measurements for GKH adapter protocol v1.

Stdlib-only, Python 3.9+ compatible. Measures the three real production
adapters through the real host CLI (`bench` and `invoke`) against a temporary
git repository, plus host startup and direct git baselines. Writes
measurements.json and MEASUREMENTS.md only after all three adapters have been
measured successfully.
"""

import argparse
import datetime
import json
import math
import os
import platform
import re
import select
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PHASE1 = REPO_ROOT / "phase1"
HOST_BIN = PHASE1 / "host-rs" / "target" / "debug" / "gkh-adapter-host"
HOST_DIR = PHASE1 / "host-rs"
RUST_GUEST_DIR = PHASE1 / "adapters" / "rust_gitops"
CONFORMANCE_REPORT = PHASE1 / "conformance" / "last_run.json"
OUT_JSON = PHASE1 / "measurements" / "measurements.json"
OUT_MD = PHASE1 / "measurements" / "MEASUREMENTS.md"

PROTOCOL_VERSION = "gkh-adapter/1.0"
DEFAULT_LIMITS = {
    "init_timeout_ms": 2000,
    "invoke_timeout_ms": 10000,
    "exec_timeout_ms": 5000,
    "max_output_bytes": 1048576,
    "wasm_fuel": 50000000,
    "wasm_memory_bytes": 16777216,
}
PERMISSIONS = {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}

ADAPTERS = [
    {
        "id": "python-gitops",
        "language": "python",
        "transport": "stdio-jsonrpc",
        "kind": "sidecar",
        "descriptor": PHASE1 / "adapters" / "python_gitops" / "descriptor.json",
    },
    {
        "id": "node-gitops",
        "language": "javascript",
        "transport": "stdio-jsonrpc",
        "kind": "sidecar",
        "descriptor": PHASE1 / "adapters" / "node_gitops" / "descriptor.json",
    },
    {
        "id": "rust-gitops",
        "language": "rust",
        "transport": "wasm-core",
        "kind": "wasm",
        "descriptor": PHASE1 / "adapters" / "rust_gitops" / "descriptor.json",
    },
]

GIT_ENV_FIXED = {
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
    "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
    "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
}

BENCH_ITERATIONS = 30
CLI_INVOKE_REPETITIONS = 8
HOST_BASELINE_REPETITIONS = 10
DIRECT_GIT_REPETITIONS = 30


def canonical_json_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def estimate(value):
    return len(canonical_json_bytes(value)) // 4


def round3(x):
    return round(float(x), 3)


def latency_summary(values):
    vals = [float(v) for v in values]
    if not vals:
        return None
    s = sorted(vals)
    n = len(s)
    median = statistics.median(s)
    p95 = s[math.ceil(0.95 * n) - 1]
    return {
        "count": n,
        "min_ms": round3(s[0]),
        "max_ms": round3(s[-1]),
        "mean_ms": round3(sum(s) / n),
        "median_ms": round3(median),
        "p95_ms": round3(p95),
        "total_ms": round3(sum(s)),
    }


def run_cmd(argv, cwd=REPO_ROOT, env=None, timeout=120):
    start = time.monotonic()
    proc = subprocess.run(
        [str(a) for a in argv],
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    elapsed_ms = (time.monotonic() - start) * 1000.0
    return proc.returncode, proc.stdout, proc.stderr, elapsed_ms


def parse_time_l_stderr(text):
    rss = None
    real = None
    for line in text.splitlines():
        m = re.search(r"^\s*(\d+)\s+maximum resident set size\s*$", line)
        if m:
            rss = int(m.group(1))
        m = re.match(r"^\s*([0-9.]+)\s+real\s+", line)
        if m:
            real = float(m.group(1))
    return real, rss


def resolve_descriptor_path(descriptor_path, raw):
    p = Path(raw)
    if not p.is_absolute():
        p = descriptor_path.parent / p
    return p.resolve()


def setup_git_repo(tmp_root):
    ws = tmp_root / "ws"
    ws.mkdir(parents=True)
    env = os.environ.copy()
    env.update(GIT_ENV_FIXED)
    env["GIT_CEILING_DIRECTORIES"] = str(tmp_root)
    env["LC_ALL"] = "C"
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_OPTIONAL_LOCKS"] = "0"
    env["GIT_CONFIG_NOSYSTEM"] = "1"

    def git(args):
        proc = subprocess.run(
            ["git"] + args, cwd=str(ws), env=env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            encoding="utf-8", errors="replace",
        )
        if proc.returncode != 0:
            raise RuntimeError("git %s failed: %s" % (args, proc.stderr))
        return proc

    git(["init", "-q", "-b", "main"])
    (ws / "a.txt").write_text("one\n", encoding="utf-8")
    git(["add", "a.txt"])
    git(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"])

    policy = {
        "protocol_version": PROTOCOL_VERSION,
        "workspace": str(ws),
        "permissions": PERMISSIONS,
        "limits": DEFAULT_LIMITS,
        "allowed_verbs": ["git_status"],
    }
    policy_path = tmp_root / "policy.json"
    policy_path.write_text(json.dumps(policy, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
    return ws, policy_path, env


class SidecarProbe:
    def __init__(self, argv, cwd, env):
        self.proc = subprocess.Popen(
            argv, cwd=str(cwd), env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            bufsize=0,
        )
        self.buf = b""

    def request(self, req_id, method, params, timeout=15.0):
        msg = {"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}
        self.proc.stdin.write(json.dumps(msg, separators=(",", ":")).encode("utf-8") + b"\n")
        self.proc.stdin.flush()
        fd = self.proc.stdout.fileno()
        deadline = time.monotonic() + timeout
        while True:
            if b"\n" in self.buf:
                line, self.buf = self.buf.split(b"\n", 1)
                if line.strip():
                    return json.loads(line.decode("utf-8"))
                continue
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out waiting for sidecar")
            r, _, _ = select.select([fd], [], [], remaining)
            if not r:
                raise TimeoutError("timed out waiting for sidecar")
            chunk = os.read(fd, 65536)
            if not chunk:
                raise EOFError("sidecar stdout closed")
            self.buf += chunk

    def close(self):
        if self.proc.poll() is None:
            try:
                self.proc.kill()
            except OSError:
                pass
        try:
            self.proc.wait(timeout=1.0)
        except Exception:  # noqa: BLE001
            pass
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            try:
                if stream:
                    stream.close()
            except Exception:  # noqa: BLE001
                pass


def probe_manifest(adapter, env):
    descriptor_path = adapter["descriptor"]
    descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
    if descriptor["kind"] == "sidecar":
        argv = []
        for elem in descriptor["command"]:
            if "/" in elem and not os.path.isabs(elem):
                argv.append(str((descriptor_path.parent / elem).resolve()))
            else:
                argv.append(elem)
        probe = SidecarProbe(argv, descriptor_path.parent, env)
        try:
            resp = probe.request(1, "manifest", {})
            if "error" in resp or not isinstance(resp.get("result"), dict):
                raise RuntimeError("sidecar manifest failed: %s" % resp)
            return resp["result"]
        finally:
            probe.close()
    module_path = resolve_descriptor_path(descriptor_path, descriptor["module"])
    script = r"""
const fs = require('fs');
const bytes = fs.readFileSync(process.env.GKH_MODULE_PATH);
const mod = new WebAssembly.Module(bytes);
const imports = {};
for (const imp of WebAssembly.Module.imports(mod)) {
  if (!imports[imp.module]) imports[imp.module] = {};
  if (imp.kind === 'function') imports[imp.module][imp.name] = (..._a) => 0;
}
const inst = new WebAssembly.Instance(mod, imports);
const exp = inst.exports;
const packed = exp.gkh_manifest();
const len = Number(packed & 0xffffffffn);
const ptr = Number((packed >> 32n) & 0xffffffffn);
const mem = new Uint8Array(exp.memory.buffer);
process.stdout.write(new TextDecoder('utf-8').decode(mem.slice(ptr, ptr + len)));
"""
    env2 = env.copy()
    env2["GKH_MODULE_PATH"] = str(module_path)
    rc, stdout, stderr, elapsed = run_cmd(["node", "-e", script], cwd=REPO_ROOT, env=env2, timeout=30)
    if rc != 0:
        raise RuntimeError("wasm manifest probe failed: %s" % stderr)
    return json.loads(stdout)


def source_loc(adapter):
    descriptor_path = adapter["descriptor"]
    descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
    files = []
    total_lines = 0
    total_nonblank = 0
    total_bytes = 0
    for rel in descriptor.get("source_paths", []):
        p = resolve_descriptor_path(descriptor_path, rel)
        text = p.read_text(encoding="utf-8", errors="replace")
        lines = text.splitlines()
        nonblank = sum(1 for ln in lines if ln.strip())
        size = p.stat().st_size
        files.append({
            "path": rel,
            "bytes": size,
            "lines": len(lines),
            "nonblank_lines": nonblank,
        })
        total_lines += len(lines)
        total_nonblank += nonblank
        total_bytes += size
    result = {
        "files": files,
        "total_lines": total_lines,
        "total_nonblank_lines": total_nonblank,
        "total_bytes": total_bytes,
    }
    if adapter["id"] == "python-gitops":
        plugin = REPO_ROOT / "grounded-kernel" / "src" / "grounded_kernel" / "plugins" / "gitops.py"
        if plugin.exists():
            result["reused_plugin"] = {
                "path": str(plugin.relative_to(REPO_ROOT)),
                "file_lines": len(plugin.read_text(encoding="utf-8", errors="replace").splitlines()),
                "note": "Python control adapter imports and calls gitops.git_status unchanged; reused plugin lines are not counted in adapter total_lines.",
            }
    return result


def conformance_reference():
    if not CONFORMANCE_REPORT.exists():
        return {"report": "phase1/conformance/last_run.json", "available": False, "note": "conformance report not present at measurement time"}
    try:
        report = json.loads(CONFORMANCE_REPORT.read_text(encoding="utf-8"))
        return {
            "report": "phase1/conformance/last_run.json",
            "available": True,
            "generated_at": report.get("generated_at"),
            "summary": report.get("summary"),
            "host_unit_tests_rc": (report.get("host_unit_tests") or {}).get("rc"),
        }
    except Exception as exc:  # noqa: BLE001
        return {"report": "phase1/conformance/last_run.json", "available": False, "note": "failed to parse: %s" % exc}


def ensure_prereqs():
    env = os.environ.copy()
    if not HOST_BIN.exists():
        rc, out, err, elapsed = run_cmd(["cargo", "build", "--offline"], cwd=HOST_DIR, env=env, timeout=600)
        if rc != 0:
            raise RuntimeError("host build failed: %s" % err[-1000:])
    if not HOST_BIN.exists():
        raise RuntimeError("host binary missing after build: %s" % HOST_BIN)
    descriptor_path = [a for a in ADAPTERS if a["kind"] == "wasm"][0]["descriptor"]
    descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
    wasm_path = resolve_descriptor_path(descriptor_path, descriptor["module"])
    if not wasm_path.exists():
        rc, out, err, elapsed = run_cmd(
            ["cargo", "build", "--release", "--target", "wasm32-unknown-unknown", "--offline"],
            cwd=RUST_GUEST_DIR, env=env, timeout=600,
        )
        if rc != 0:
            raise RuntimeError("rust guest build failed: %s" % err[-1000:])
    if not wasm_path.exists():
        raise RuntimeError("rust guest wasm missing: %s" % wasm_path)


def timestamp_now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f+00:00")


def write_markdown(data, path):
    lines = []
    lines.append("# Phase 1 Overhead Measurements")
    lines.append("")
    lines.append("Generated: `%s`" % data["generated_at"])
    lines.append("")
    lines.append("All numbers below were produced by `phase1/measurements/run_measurements.py` using the real `gkh-adapter-host` binary and the three real production adapters against a temporary git repository. No numbers are estimated or fabricated.")
    lines.append("")
    lines.append("## Method")
    lines.append("")
    m = data["method"]
    lines.append("- Host: `%s`" % data["environment"]["host_binary"])
    lines.append("- Bench iterations per adapter: `%d` (one adapter process/WASM instance reused per bench run)" % m["bench_iterations"])
    lines.append("- CLI single-invocation repetitions per adapter: `%d`" % m["invoke_cli_repetitions"])
    lines.append("- Latency source: host `bench` JSON (`manifest_ms`, `init_ms`, `invoke_ms[]`, `shutdown_ms`); external wall time measured in Python around the CLI process.")
    lines.append("- Peak RSS: %s" % m["peak_rss_method"])
    lines.append("- Manifest sizes: canonical compact JSON UTF-8 bytes and `bytes // 4` token estimate, collected by querying each real adapter's manifest (JSON-RPC `manifest` for sidecars; `gkh_manifest` via Node WebAssembly instantiation for the WASM guest).")
    lines.append("- Conformance reference: `%s`" % (data["conformance"].get("report")))
    lines.append("")
    lines.append("## Environment")
    lines.append("")
    for k in sorted(data["environment"].keys()):
        if k == "host_binary":
            continue
        lines.append("- %s: `%s`" % (k, data["environment"][k]))
    lines.append("")
    lines.append("## Host and operation baselines")
    lines.append("")
    hb = data["host_baseline"]
    lines.append("| baseline | count | min ms | median ms | mean ms | p95 ms | max ms |")
    lines.append("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for key, label in [
        ("host_version_cli", "`gkh-adapter-host --version` process wall"),
        ("direct_git_status", "direct `git status --porcelain -b` (temp repo)"),
    ]:
        s = hb[key]
        lines.append("| %s | %d | %.3f | %.3f | %.3f | %.3f | %.3f |" % (
            label, s["count"], s["min_ms"], s["median_ms"], s["mean_ms"], s["p95_ms"], s["max_ms"]))
    if hb.get("direct_python_plugin_git_status"):
        s = hb["direct_python_plugin_git_status"]
        lines.append("| direct Python `gitops.git_status` (warm, venv) | %d | %.3f | %.3f | %.3f | %.3f | %.3f |" % (
            s["count"], s["min_ms"], s["median_ms"], s["mean_ms"], s["p95_ms"], s["max_ms"]))
    lines.append("")
    lines.append("## Manifest and discovery catalog size")
    lines.append("")
    lines.append("| adapter | transport | manifest bytes | manifest token estimate | discovery bytes | discovery token estimate |")
    lines.append("| :--- | :--- | ---: | ---: | ---: | ---: |")
    for aid, a in data["adapters"].items():
        lines.append("| %s | %s | %d | %d | %d | %d |" % (
            aid, a["transport_kind"], a["manifest"]["bytes"], a["manifest"]["token_estimate"],
            a["discovery_catalog"]["bytes"], a["discovery_catalog"]["token_estimate"]))
    lines.append("")
    lines.append("## Bench latency and memory (iterations = %d)" % m["bench_iterations"])
    lines.append("")
    lines.append("| adapter | manifest_ms | init_ms | invoke min | invoke median | invoke mean | invoke p95 | invoke max | total invoke ms | bench wall ms | host peak RSS bytes | shutdown_ms |")
    lines.append("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for aid, a in data["adapters"].items():
        b = a["bench"]
        s = b["summary"]
        rss = b.get("peak_rss_bytes")
        lines.append("| %s | %.3f | %.3f | %.3f | %.3f | %.3f | %.3f | %.3f | %.3f | %.3f | %s | %.3f |" % (
            aid, b["manifest_ms"], b["init_ms"], s["min_ms"], s["median_ms"], s["mean_ms"],
            s["p95_ms"], s["max_ms"], s["total_ms"], b["wall_time_ms"],
            "n/a" if rss is None else str(rss), b["shutdown_ms"]))
    lines.append("")
    lines.append("Host `bench` summary values matched the runner's recomputation from `invoke_ms` for every adapter; `ok_count == iterations` and `error_count == 0` for all three.")
    lines.append("")
    lines.append("## Single CLI invocation wall time")
    lines.append("")
    lines.append("Full process wall time for `gkh-adapter-host invoke` (includes host process startup, adapter manifest/initialize/invoke/shutdown for that process), repetitions = %d:" % m["invoke_cli_repetitions"])
    lines.append("")
    lines.append("| adapter | min ms | median ms | mean ms | p95 ms | max ms | one-shot peak RSS bytes |")
    lines.append("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for aid, a in data["adapters"].items():
        s = a["cli_invoke"]["summary"]
        rss = a["cli_invoke"].get("peak_rss_bytes")
        lines.append("| %s | %.3f | %.3f | %.3f | %.3f | %.3f | %s |" % (
            aid, s["min_ms"], s["median_ms"], s["mean_ms"], s["p95_ms"], s["max_ms"],
            "n/a" if rss is None else str(rss)))
    lines.append("")
    lines.append("## Adapter source size and implementation effort notes")
    lines.append("")
    lines.append("| adapter | source files | total lines | nonblank lines | bytes |")
    lines.append("| :--- | :--- | ---: | ---: | ---: |")
    for aid, a in data["adapters"].items():
        loc = a["source_loc"]
        files = ", ".join(f["path"] for f in loc["files"])
        lines.append("| %s | %s | %d | %d | %d |" % (
            aid, files, loc["total_lines"], loc["total_nonblank_lines"], loc["total_bytes"]))
    lines.append("")
    for note in data["implementation_effort_notes"]["notes"]:
        lines.append("- " + note)
    lines.append("")
    lines.append("## Conformance result reference")
    lines.append("")
    conf = data["conformance"]
    if conf.get("available"):
        s = conf.get("summary") or {}
        lines.append("Reference: `%s` (generated `%s`), exit_code=%s, total=%s passed=%s failed=%s skipped=%s, host cargo test rc=%s." % (
            conf.get("report"), conf.get("generated_at"), s.get("exit_code"), s.get("total"),
            s.get("passed"), s.get("failed"), s.get("skipped"), conf.get("host_unit_tests_rc")))
    else:
        lines.append("Not available at measurement time: %s" % conf.get("note"))
    lines.append("")
    lines.append("## Honest caveats")
    lines.append("")
    for c in data["caveats"]:
        lines.append("- " + c)
    lines.append("")
    path.write_text("\n".join(lines), encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description="Phase 1 GKH adapter overhead measurements")
    parser.add_argument("--iterations", type=int, default=BENCH_ITERATIONS)
    parser.add_argument("--out-json", default=str(OUT_JSON))
    parser.add_argument("--out-md", default=str(OUT_MD))
    args = parser.parse_args(argv)
    if args.iterations < 1 or args.iterations > 10000:
        print("iterations must be 1..10000", file=sys.stderr)
        return 2
    out_json = Path(args.out_json)
    out_md = Path(args.out_md)
    if not out_json.is_absolute():
        out_json = (Path.cwd() / out_json).resolve()
    if not out_md.is_absolute():
        out_md = (Path.cwd() / out_md).resolve()

    try:
        ensure_prereqs()
    except Exception as exc:  # noqa: BLE001
        print("prerequisite failure: %s" % exc, file=sys.stderr)
        return 1

    tmp_root = Path(tempfile.mkdtemp(prefix="gkh-p1-meas-")).resolve()
    try:
        ws, policy_path, git_env = setup_git_repo(tmp_root)
        env = os.environ.copy()
        env["GIT_CEILING_DIRECTORIES"] = str(tmp_root)
        env["LC_ALL"] = "C"
        env["GIT_TERMINAL_PROMPT"] = "0"

        # environment versions
        def version(argv):
            try:
                rc, out, err, el = run_cmd(argv, cwd=REPO_ROOT, env=env, timeout=15)
                if rc == 0:
                    return out.strip().splitlines()[0] if out.strip() else "unknown"
            except Exception:  # noqa: BLE001
                pass
            return "unavailable"

        env_info = {
            "platform": platform.platform(),
            "python": sys.version.split()[0],
            "node": version(["node", "--version"]),
            "rustc": version(["rustc", "--version"]),
            "cargo": version(["cargo", "--version"]),
            "git": version(["git", "--version"]),
            "host_binary": str(HOST_BIN.relative_to(REPO_ROOT)),
        }

        # host version baseline
        version_times = []
        for _ in range(HOST_BASELINE_REPETITIONS):
            rc, out, err, ms = run_cmd([str(HOST_BIN), "--version"], cwd=REPO_ROOT, env=env)
            if rc != 0 or out != "gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n":
                raise RuntimeError("host --version failed: rc=%s out=%r err=%r" % (rc, out, err))
            version_times.append(ms)

        # direct git baseline
        git_times = []
        for _ in range(DIRECT_GIT_REPETITIONS):
            t0 = time.monotonic()
            proc = subprocess.run(["git", "status", "--porcelain", "-b"], cwd=str(ws), env=git_env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            dt = (time.monotonic() - t0) * 1000.0
            if proc.returncode != 0:
                raise RuntimeError("direct git status failed")
            git_times.append(dt)

        host_baseline = {
            "host_version_cli": latency_summary(version_times),
            "direct_git_status": latency_summary(git_times),
        }

        # optional direct Python plugin baseline (warm, in a separate venv python process)
        venv_python = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
        if venv_python.exists():
            baseline_script = r"""
import json, subprocess, sys, time
sys.path.insert(0, sys.argv[1])
from grounded_kernel.plugins import gitops
path = sys.argv[2]
n = int(sys.argv[3])
class R:
    def __init__(self, p): self.returncode=p.returncode; self.stdout=p.stdout; self.stderr=p.stderr
class Ctx:
    def run(self, argv, receipts, timeout=None, cwd=None, env=None):
        p = subprocess.run(argv, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        return R(p)
    def respond(self, payload, receipts, budget=400):
        return payload
ctx = Ctx()
times = []
for _ in range(n):
    t0 = time.perf_counter()
    payload = gitops.git_status(ctx, path=path, budget=400)
    times.append((time.perf_counter() - t0) * 1000.0)
    if payload.get("available") is not True:
        raise SystemExit("unexpected payload")
print(json.dumps({"times_ms": times}))
"""
            try:
                rc, out, err, el = run_cmd(
                    [str(venv_python), "-c", baseline_script, str(REPO_ROOT / "grounded-kernel" / "src"), str(ws), str(DIRECT_GIT_REPETITIONS)],
                    cwd=REPO_ROOT, env=env, timeout=60,
                )
                if rc == 0:
                    times = json.loads(out)["times_ms"]
                    host_baseline["direct_python_plugin_git_status"] = latency_summary(times)
                    host_baseline["direct_python_plugin_git_status"]["method"] = "warm in-process gitops.git_status with subprocess-backed ctx (excludes one-time Python startup)"
                else:
                    host_baseline["direct_python_plugin_git_status"] = {"available": False, "note": err[-300:]}
            except Exception as exc:  # noqa: BLE001
                host_baseline["direct_python_plugin_git_status"] = {"available": False, "note": str(exc)}

        adapters_out = {}
        has_time = os.path.exists("/usr/bin/time")
        peak_rss_method = (
            "macOS /usr/bin/time -l 'maximum resident set size' (bytes) for the host process; "
            "the sidecar/WASM guest runs inside or alongside the host invocation as described in caveats"
            if has_time else "unavailable (/usr/bin/time not present); not fabricated"
        )

        for adapter in ADAPTERS:
            if not adapter["descriptor"].exists():
                raise RuntimeError("missing descriptor %s" % adapter["descriptor"])
            # manifest probe
            try:
                manifest = probe_manifest(adapter, env)
            except Exception as exc:  # noqa: BLE001
                raise RuntimeError("%s manifest probe failed: %s" % (adapter["id"], exc))
            manifest_bytes = len(canonical_json_bytes(manifest))
            manifest_tokens = estimate(manifest)

            # discovery catalog via host
            rc, dout, derr, dms = run_cmd(
                [str(HOST_BIN), "discover", "--adapter", str(adapter["descriptor"]), "--policy", str(policy_path)],
                cwd=REPO_ROOT, env=env, timeout=30,
            )
            if rc != 0:
                raise RuntimeError("%s discover failed: %s" % (adapter["id"], derr))
            catalog = json.loads(dout)
            catalog_bytes = len(dout.rstrip("\n").encode("utf-8"))
            catalog_tokens = catalog.get("token_estimate")

            # bench with time -l for peak RSS
            bench_cmd = [
                str(HOST_BIN), "bench",
                "--adapter", str(adapter["descriptor"]),
                "--policy", str(policy_path),
                "--verb", "git_status",
                "--args", '{"path":"."}',
                "--budget", "400",
                "--iterations", str(args.iterations),
            ]
            if has_time:
                rc, bout, berr, bwall = run_cmd(["/usr/bin/time", "-l"] + bench_cmd, cwd=REPO_ROOT, env=env, timeout=120)
                time_real, peak_rss = parse_time_l_stderr(berr)
            else:
                rc, bout, berr, bwall = run_cmd(bench_cmd, cwd=REPO_ROOT, env=env, timeout=120)
                time_real, peak_rss = None, None
            if rc != 0:
                raise RuntimeError("%s bench failed rc=%s stderr=%s" % (adapter["id"], rc, berr[-1000:]))
            if bout.count("\n") != 1 or not bout.endswith("\n"):
                raise RuntimeError("%s bench stdout not one line: %r" % (adapter["id"], bout[:200]))
            bench = json.loads(bout)
            if bench.get("iterations") != args.iterations:
                raise RuntimeError("%s bench iterations mismatch" % adapter["id"])
            if bench.get("ok_count") != args.iterations or bench.get("error_count") != 0:
                raise RuntimeError("%s bench errors: ok_count=%s error_count=%s runs=%s" % (adapter["id"], bench.get("ok_count"), bench.get("error_count"), bench.get("runs")))
            invoke_ms = bench["invoke_ms"]
            if len(invoke_ms) != args.iterations:
                raise RuntimeError("%s bench invoke_ms len mismatch" % adapter["id"])
            recomputed = latency_summary(invoke_ms)
            host_summary = bench.get("summary") or {}
            for k in ("min_ms", "max_ms", "mean_ms", "median_ms", "p95_ms", "total_ms"):
                if k not in host_summary or abs(float(host_summary[k]) - float(recomputed[k])) > 0.01:
                    raise RuntimeError("%s bench summary %s mismatch: host=%r recomputed=%r" % (adapter["id"], k, host_summary.get(k), recomputed.get(k)))

            # single CLI invoke wall timings (plain process, no time wrapper)
            invoke_times = []
            for _ in range(CLI_INVOKE_REPETITIONS):
                rc2, iout, ierr, ims = run_cmd(
                    [str(HOST_BIN), "invoke", "--adapter", str(adapter["descriptor"]),
                     "--policy", str(policy_path), "--verb", "git_status",
                     "--args", '{"path":"."}', "--budget", "400"],
                    cwd=REPO_ROOT, env=env, timeout=60,
                )
                if rc2 != 0:
                    raise RuntimeError("%s invoke failed: %s" % (adapter["id"], ierr))
                ienv = json.loads(iout)
                if ienv.get("ok") is not True:
                    raise RuntimeError("%s invoke not ok: %r" % (adapter["id"], ienv))
                invoke_times.append(ims)

            # peak RSS for a single CLI invoke
            invoke_rss = None
            if has_time:
                rc3, iout3, ierr3, ims3 = run_cmd(
                    ["/usr/bin/time", "-l", str(HOST_BIN), "invoke",
                     "--adapter", str(adapter["descriptor"]), "--policy", str(policy_path),
                     "--verb", "git_status", "--args", '{"path":"."}', "--budget", "400"],
                    cwd=REPO_ROOT, env=env, timeout=60,
                )
                if rc3 != 0:
                    raise RuntimeError("%s timed invoke failed: %s" % (adapter["id"], ierr3[-500:]))
                _, invoke_rss = parse_time_l_stderr(ierr3)

            loc = source_loc(adapter)
            adapters_out[adapter["id"]] = {
                "descriptor": str(adapter["descriptor"].relative_to(REPO_ROOT)),
                "language": adapter["language"],
                "transport": adapter["transport"],
                "transport_kind": adapter["kind"],
                "manifest": {
                    "bytes": manifest_bytes,
                    "token_estimate": manifest_tokens,
                    "verb_count": len(manifest.get("verbs", {})),
                },
                "discovery_catalog": {
                    "bytes": catalog_bytes,
                    "token_estimate": catalog_tokens,
                    "filtered": catalog.get("filtered"),
                    "discover_wall_ms": round3(dms),
                },
                "bench": {
                    "iterations": bench["iterations"],
                    "manifest_ms": bench["manifest_ms"],
                    "init_ms": bench["init_ms"],
                    "invoke_ms": invoke_ms,
                    "summary": recomputed,
                    "host_summary": host_summary,
                    "ok_count": bench["ok_count"],
                    "error_count": bench["error_count"],
                    "shutdown_ms": bench["shutdown_ms"],
                    "wall_time_ms": round3(bwall),
                    "time_l_real_s": time_real,
                    "peak_rss_bytes": peak_rss,
                    "peak_rss_method": peak_rss_method,
                },
                "cli_invoke": {
                    "repetitions": CLI_INVOKE_REPETITIONS,
                    "wall_ms": [round3(x) for x in invoke_times],
                    "summary": latency_summary(invoke_times),
                    "peak_rss_bytes": invoke_rss,
                    "ok": True,
                },
                "source_loc": loc,
            }

        # host source LOC for effort notes
        host_loc = 0
        host_files = sorted((HOST_DIR / "src").glob("*.rs"))
        for p in host_files:
            host_loc += len(p.read_text(encoding="utf-8", errors="replace").splitlines())
        effort_notes = [
            "Adapter source counts are the descriptor `source_paths` only (no target/, caches, fixtures, or reused grounded-kernel code).",
            "Python control adapter is a thin JSON-RPC shim that reuses grounded-kernel `plugins/gitops.py:git_status` unchanged; it carries no subprocess/network implementation itself (audited cooperative sidecar).",
            "Node adapter is a dependency-free ESM sidecar using only `node:readline` and host-brokered `host/exec`; its manifest/error handling is hand-written.",
            "Rust guest is `#![no_std]` + `alloc` with a hand-written JSON parser/writer, static arena allocator and only the four `gkh.*` host imports; imports are statically audited and enforced by the host (hard WASM sandbox).",
            "Host implementation (`phase1/host-rs/src/*.rs`) is %d lines across %d files excluding tests/target, covering policy/manifest validation, sidecar JSON-RPC, wasmtime engine/limits, receipts/seals, budget/truncation and CLI." % (host_loc, len(host_files)),
            "Conformance fixtures under `phase1/conformance/fixtures/` are test-only adapters (including four small Rust/WASM fixtures built offline); they are not production code and are excluded from sidecar source audits.",
        ]

        report = {
            "measurements_schema": "gkh-phase1-measurements/1.0",
            "generated_at": timestamp_now(),
            "environment": env_info,
            "method": {
                "bench_iterations": args.iterations,
                "invoke_cli_repetitions": CLI_INVOKE_REPETITIONS,
                "host_baseline_repetitions": HOST_BASELINE_REPETITIONS,
                "direct_git_repetitions": DIRECT_GIT_REPETITIONS,
                "latency_source": "real gkh-adapter-host bench (single adapter process/instance reused) and per-invocation CLI wall timing",
                "peak_rss_method": peak_rss_method,
                "manifest_probe": "sidecar JSON-RPC manifest; WASM gkh_manifest through Node WebAssembly instantiation",
                "workspace": "fresh git repo (main branch, a.txt committed) under system temp dir; policy workspace absolute; GIT_CEILING_DIRECTORIES isolated",
                "conformance_report": str(CONFORMANCE_REPORT.relative_to(REPO_ROOT)),
            },
            "host_baseline": host_baseline,
            "adapters": adapters_out,
            "conformance": conformance_reference(),
            "implementation_effort_notes": {
                "host_source_files": [str(p.relative_to(REPO_ROOT)) for p in host_files],
                "host_source_lines": host_loc,
                "notes": effort_notes,
            },
            "caveats": [
                "Sidecars (Python/Node) are audited cooperative processes, not OS-sandboxed: the host brokers commands and audits sources statically, but a malicious sidecar could read files or spawn processes directly with user privileges. WASM is a hard sandbox with no WASI/fs/net/process imports plus fuel, memory and epoch limits.",
                "Python/Node sidecar numbers include per-process interpreter startup (spawn + manifest + initialize); Node warm JIT and Python import time contribute to manifest_ms/init_ms. The WASM column includes wasmtime compilation/instantiation overhead and host fuel/epoch instrumentation.",
                "`manifest_ms` from host `bench` includes adapter startup plus the single manifest call/compile+instantiate; `init_ms` is initialize/gkh_init; `invoke_ms` is a full host invocation including callback execution (real `git status`), budget enforcement and envelope assembly. `shutdown_ms` includes sidecar shutdown/drop.",
                "Peak RSS comes from macOS `/usr/bin/time -l` `maximum resident set size` for the host CLI process and is reported in bytes. It may include child-process rusage reported to the parent by wait4 (especially sidecar memory) and is not a per-component breakdown; WASM guest memory is bounded by policy and lives inside the host process.",
                "Wall time for the benchmark CLI includes Python subprocess + `/usr/bin/time` wrapper overhead (~small relative to the 30-iteration loop); per-invocation CLI wall time includes full OS process startup and teardown, so it is much larger than the in-process bench `invoke_ms`.",
                "Timing was measured on a single local macOS machine under light load; run-to-run variance exists and these numbers are informational, not conformance pass/fail criteria.",
                "The host binary is the debug build (`target/debug/gkh-adapter-host`) because Phase 1 builds with `cargo build --offline`; a release build would change host CPU/latency numbers.",
                "Manifest token estimates use the protocol heuristic `len(canonical_json(value)) // 4` (compact ASCII JSON UTF-8 bytes // 4); discovery catalog token estimate comes from the host's `discover` output.",
                "The direct Python plugin baseline, when present, is warm in-process and excludes Python process startup; it uses the same real `gitops.git_status` plugin with a subprocess-backed context and is a rough reference, not an apples-to-apples host-protocol comparison.",
            ],
        }

        out_json.parent.mkdir(parents=True, exist_ok=True)
        out_json.write_text(json.dumps(report, sort_keys=True, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
        write_markdown(report, out_md)
        print("measurements written: %s" % out_json)
        print("markdown written: %s" % out_md)
        for aid, a in report["adapters"].items():
            b = a["bench"]
            s = b["summary"]
            print("%s: manifest=%dB/%dtok bench manifest_ms=%.3f init_ms=%.3f invoke_median=%.3f p95=%.3f rss=%s" % (
                aid, a["manifest"]["bytes"], a["manifest"]["token_estimate"],
                b["manifest_ms"], b["init_ms"], s["median_ms"], s["p95_ms"], b.get("peak_rss_bytes")))
        return 0
    except Exception as exc:  # noqa: BLE001
        print("measurement error: %s: %s" % (type(exc).__name__, exc), file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(str(tmp_root), ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
