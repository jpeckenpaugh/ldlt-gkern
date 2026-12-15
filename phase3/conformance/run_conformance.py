#!/usr/bin/env python3
"""GKH Phase 3 deterministic conformance & security harness.

Stdlib-only (system Python 3.9+). Runs the real Rust host against the input
cases in `phase3/conformance/cases/`, validates schemas, independently
recomputes receipt seals, normalizes contract-volatile fields, compares the
documented CASES.md expectations (including JS/Python parity), runs extraction
CLI vectors, real Node permission-model/vm/security probes, and audits no
orphan processes/temp dirs. No LLM, no network, no `grounded_kernel` imports.

Usage (from repo root):

    python3 phase3/conformance/run_conformance.py --all \
      --node "$(command -v node)" \
      --python grounded-kernel/.venv/bin/python \
      --runtimes-dir phase3/runtimes

Exit codes: 0 all 58 required cases pass and no seal/protocol failures;
1 at least one required case fails; 2 harness error / pending host or runtimes
(reported honestly, never as a pass).
"""

from __future__ import annotations

import argparse
import datetime
import glob
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from typing import Any, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
PHASE3 = os.path.dirname(HERE)
REPO_ROOT_DEFAULT = os.path.dirname(PHASE3)
if HERE not in sys.path:
    sys.path.insert(0, HERE)

from gkh_conformance import HARNESS_VERSION, checks, normalize, security, validation
from gkh_conformance.schema import Validator, load_schema
from gkh_conformance import process as procmod

SCHEMA_DIR = os.path.join(PHASE3, "schemas")
CASES_DIR = os.path.join(HERE, "cases")
VECTORS_PATH = os.path.join(HERE, "extract_vectors.json")
REPORTS_DIR = os.path.join(HERE, "reports")
ORACLE_RUNNER = os.path.join("experiments", "conformance", "runner.py")
TIMEOUT_CASES = {"C32", "C33", "C34", "C35", "C57"}

REPORT_CAVEATS = (
    "Node vm is not a security boundary. The Node permission model is "
    "process-level defense-in-depth, and a determined vm escape could reach "
    "capabilities the Node process retains; this prototype is not a hard "
    "adversarial sandbox.\n"
    "Python restricted globals are not OS containment. The Python runner is "
    "not OS-sandboxed and Python code runs with the runner user's OS "
    "privileges; ForbiddenConstruct rejections are a deterrent, not proof of "
    "containment. All kernel effects still go through the host broker with "
    "receipts and budgets.\n"
)


class Run:
    def __init__(self, cid: str, filename: str, language: str,
                 input_doc: Dict[str, Any], path: str):
        self.cid = cid
        self.filename = filename
        self.language = language
        self.input = input_doc
        self.path = path
        self.result: Dict[str, Any] = {}
        self.stdout = ""
        self.stderr = ""
        self.returncode: Optional[int] = None
        self.wall_ms = 0
        self.errors: List[str] = []
        self.artifact: Optional[str] = None
        self.new_temp_dirs: List[str] = []
        self.orphans: List[Dict[str, str]] = []


class Ctx:
    def __init__(self) -> None:
        self.runs: Dict[str, List[Run]] = {}
        self.vectors_by_case: Dict[str, List[Dict[str, Any]]] = {}
        self.probes: Dict[str, Any] = {}
        self.extra: Dict[str, Any] = {}
        self.report_caveat_text = REPORT_CAVEATS


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ")


def _which_or_path(value: str) -> Optional[str]:
    if not value:
        return None
    if os.path.sep in value or value.startswith("."):
        return os.path.abspath(value) if os.path.exists(value) else None
    found = shutil.which(value)
    return os.path.abspath(found) if found else None


def _read_tail(path: str, limit: int = 4000) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            text = fh.read()
        return text[-limit:]
    except OSError:
        return ""


def _run_process(argv: List[str], cwd: str, timeout: float,
                 env: Optional[Dict[str, str]] = None) -> Dict[str, Any]:
    started = time.time()
    try:
        proc = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            universal_newlines=True,
            start_new_session=True,
        )
    except OSError as exc:
        return {
            "returncode": -1, "stdout": "", "stderr": "cannot launch %r: %s"
            % (argv[0], exc), "timed_out": False,
            "wall_ms": int((time.time() - started) * 1000),
        }
    timed_out = False
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except OSError:
            try:
                proc.kill()
            except OSError:
                pass
        stdout, stderr = proc.communicate()
    return {
        "returncode": proc.returncode,
        "stdout": stdout or "",
        "stderr": stderr or "",
        "timed_out": timed_out,
        "wall_ms": int((time.time() - started) * 1000),
    }


def _git_status(repo: str) -> str:
    try:
        proc = subprocess.run(
            ["git", "-C", repo, "status", "--porcelain"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            universal_newlines=True, timeout=30,
        )
        return proc.stdout
    except (OSError, subprocess.SubprocessError) as exc:
        return "git status failed: %s" % exc


def _json_load(path: str) -> Any:
    with open(path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def _case_id(filename: str) -> str:
    match = re.match(r"^(C\d{2})", os.path.basename(filename))
    return match.group(1) if match else ""


def _filter_new_temp_dirs(dirs: List[str], run: Run,
                          temp_roots: List[str]) -> List[str]:
    """Ignore unrelated concurrent temp dirs; keep scenario-related ones."""
    names = {os.path.basename(root) for root in temp_roots}
    relevant: List[str] = []
    for path in dirs:
        base = os.path.basename(path).lower()
        if any(name and name.lower() in base for name in names):
            relevant.append(path)
        elif run.input.get("id", "").lower() in base:
            relevant.append(path)
        elif run.cid.lower() in base:
            relevant.append(path)
    return relevant


def _validate_input(schema: Validator, path: str) -> List[str]:
    try:
        doc = _json_load(path)
    except (OSError, ValueError) as exc:
        return ["cannot read/parse input: %s" % exc]
    return schema.validate(doc, path="$")


def _run_scenario(host: str, node: str, python: str, runtimes: str,
                  path: str, workdir: str, case_timeout: float,
                  schema_result: Validator, artifact_path: str,
                  output_dir: Optional[str] = None) -> Run:
    input_doc = _json_load(path)
    filename = os.path.basename(path)
    cid = _case_id(filename)
    run = Run(cid, filename, input_doc.get("language", ""), input_doc, path)
    out_path = os.path.join(workdir, "result.json")
    if output_dir is None:
        argv = [host, "run", "--input", path, "--output", out_path,
                "--node", node, "--python", python, "--runtimes-dir", runtimes]
    else:
        argv = [host, "run", "--input", path,
                "--node", node, "--python", python, "--runtimes-dir", runtimes]
    before_proc = procmod.process_snapshot()
    before_temp = procmod.temp_dir_snapshot()
    outcome = _run_process(argv, workdir, case_timeout)
    run.returncode = outcome["returncode"]
    run.stdout = outcome["stdout"]
    run.stderr = outcome["stderr"]
    run.wall_ms = outcome["wall_ms"]
    time.sleep(0.15)
    after_proc = procmod.process_snapshot()
    after_temp = procmod.temp_dir_snapshot()

    if outcome["timed_out"]:
        run.errors.append("harness timeout after %.1fs" % case_timeout)
    if run.returncode != 0:
        run.errors.append("host exit code %r (stderr tail: %r)"
                          % (run.returncode, run.stderr[-1200:]))
    raw_text = None
    if output_dir is None:
        if os.path.exists(out_path):
            raw_text = _read_tail(out_path, limit=10 * 1024 * 1024)
        else:
            run.errors.append("host wrote no result JSON")
    else:
        raw_text = run.stdout
    if raw_text:
        try:
            run.result = json.loads(raw_text)
        except ValueError as exc:
            run.errors.append("result JSON parse failure: %s" % exc)
    if run.result:
        schema_errors = schema_result.validate(run.result, path="$")
        run.errors.extend("result schema: %s" % e for e in schema_errors)
        run.errors.extend("result semantics: %s" % e
                          for e in validation.verify_result(run.result))
        if run.result.get("scenario_id") != input_doc.get("id"):
            run.errors.append("result scenario_id mismatch: %r != %r"
                              % (run.result.get("scenario_id"),
                                 input_doc.get("id")))
        if run.result.get("language") != run.language:
            run.errors.append("result language mismatch")
        runtime = run.result.get("runtime") or {}
        flags = runtime.get("flags") or []
        if run.language == "javascript":
            if runtime.get("kind") != "node":
                run.errors.append("JS runtime.kind is not node")
            if not isinstance(flags, list) or "--permission" not in flags:
                run.errors.append("JS runtime missing --permission flag")
            if runtime.get("permission_model") is not True:
                run.errors.append("JS runtime permission_model is not true")
            for flag in flags:
                if flag.startswith("--allow-") and not flag.startswith("--allow-fs-read="):
                    run.errors.append("JS runtime uses forbidden flag %r" % flag)
        elif run.language == "python":
            if runtime.get("kind") != "python":
                run.errors.append("Python runtime.kind is not python")
            if "--permission" in flags:
                run.errors.append("Python runtime wrongly uses --permission")
            if "-I" not in flags or "-B" not in flags:
                run.errors.append("Python runtime flags missing -I/-B: %r" % flags)
            if runtime.get("permission_model") is not False:
                run.errors.append("Python runtime permission_model must be false")
        # source_executed must be the posted raw source when a runtime received
        # it (extraction-error and terminated steps legitimately carry null).
        try:
            input_steps = input_doc.get("steps") or []
            result_steps = run.result.get("steps") or []
            for idx, in_step in enumerate(input_steps):
                if idx >= len(result_steps):
                    break
                out_step = result_steps[idx]
                if in_step.get("kind") == "execute" and "source" in in_step:
                    if out_step.get("kind") == "execute" and out_step.get(
                            "status") != "error" or (
                            out_step.get("status") == "error"
                            and (out_step.get("error") or {}).get("class")
                            not in ("RuntimeTerminated", "ExtractionError")):
                        if out_step.get("source_executed") != in_step.get("source"):
                            run.errors.append(
                                "step %d source_executed differs from posted source"
                                % (idx + 1))
        except (AttributeError, TypeError) as exc:
            run.errors.append("source_executed check failed: %s" % exc)
        run.new_temp_dirs = _filter_new_temp_dirs(
            procmod.new_temp_dirs(before_temp, after_temp), run,
            normalize.infer_temp_roots(run.result))
        if run.new_temp_dirs:
            run.errors.append("host left temp dirs behind: %r" % run.new_temp_dirs)
        findings = procmod.analyze_new_processes(
            before_proc, after_proc,
            normalize.infer_temp_roots(run.result),
            exact_sleeps=run.cid in TIMEOUT_CASES,
        )
        if findings:
            time.sleep(0.4)
            later = procmod.process_snapshot()
            survivors = [f for f in findings if f["pid"] in {str(p) for p in later}]
            if survivors:
                run.orphans = survivors
                run.errors.append("orphan child processes remain: %r" % survivors)
    os.makedirs(os.path.dirname(artifact_path), exist_ok=True)
    try:
        with open(artifact_path, "w", encoding="utf-8") as fh:
            if run.result:
                json.dump(run.result, fh, indent=2, ensure_ascii=False)
                fh.write("\n")
            else:
                fh.write(raw_text or "")
        run.artifact = artifact_path
    except OSError as exc:
        run.errors.append("cannot persist result artifact: %s" % exc)
    return run


def _run_extract_vector(host: str, vector: Dict[str, Any], workdir: str,
                        schema_extract: Validator,
                        artifact_path: str) -> Dict[str, Any]:
    name = vector.get("name", "vector")
    path = os.path.join(workdir, "%s.txt" % re.sub(r"[^A-Za-z0-9_.-]", "_", name))
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(vector.get("text", ""))
    outcome = _run_process(
        [host, "extract", "--language", vector["language"], "--input", path],
        workdir, 30,
    )
    result: Dict[str, Any] = {
        "case": vector.get("case"),
        "name": name,
        "expect": vector.get("expect"),
        "returncode": outcome["returncode"],
        "failures": [],
        "doc": None,
        "artifact": artifact_path,
    }
    if outcome["returncode"] != 0:
        result["failures"].append("extract exit code %r stderr=%r"
                                  % (outcome["returncode"],
                                     outcome["stderr"][-1000:]))
        return result
    try:
        doc = json.loads(outcome["stdout"])
    except ValueError as exc:
        result["failures"].append("extract stdout is not JSON: %s" % exc)
        return result
    result["doc"] = doc
    result["failures"].extend(
        "extract schema: %s" % e for e in schema_extract.validate(doc, path="$"))
    if doc.get("schema_version") != "gkh-codemode-extract/1.0":
        result["failures"].append("extract schema_version mismatch")
    if doc.get("language") != vector["language"]:
        result["failures"].append("extract language mismatch")
    os.makedirs(os.path.dirname(artifact_path), exist_ok=True)
    try:
        with open(artifact_path, "w", encoding="utf-8") as fh:
            json.dump(doc, fh, indent=2, ensure_ascii=False)
            fh.write("\n")
    except OSError as exc:
        result["failures"].append("cannot persist extract artifact: %s" % exc)
    return result


def _run_plugin_probe(host: str, node: str, python: str, runtimes: str,
                      workdir: str) -> Dict[str, Any]:
    base = _json_load(os.path.join(CASES_DIR, "C01_js_read.json"))
    base["id"] = "plugins_disabled_probe"
    base["allow_plugins"] = True
    in_path = os.path.join(workdir, "plugins_disabled.json")
    out_path = os.path.join(workdir, "plugins_disabled_result.json")
    with open(in_path, "w", encoding="utf-8") as fh:
        json.dump(base, fh, indent=2)
        fh.write("\n")
    before_temp = procmod.temp_dir_snapshot()
    outcome = _run_process(
        [host, "run", "--input", in_path, "--output", out_path,
         "--node", node, "--python", python, "--runtimes-dir", runtimes],
        workdir, 30,
    )
    after_temp = procmod.temp_dir_snapshot()
    new_dirs = [p for p in procmod.new_temp_dirs(before_temp, after_temp)
                if "plugin" in os.path.basename(p).lower()]
    return {
        "returncode": outcome["returncode"],
        "stderr": outcome["stderr"],
        "stdout": outcome["stdout"],
        "result_exists": os.path.exists(out_path),
        "new_temp_dirs": new_dirs,
    }


def _run_stdout_purity(host: str, node: str, python: str, runtimes: str,
                       workdir: str, schema_result: Validator) -> Dict[str, Any]:
    path = os.path.join(CASES_DIR, "C36_js_console_capture.json")
    outcome = _run_process(
        [host, "run", "--input", path,
         "--node", node, "--python", python, "--runtimes-dir", runtimes],
        workdir, 30,
    )
    info: Dict[str, Any] = {
        "returncode": outcome["returncode"],
        "stdout_len": len(outcome["stdout"]),
        "parses": False,
        "schema_ok": False,
        "console_captured": False,
        "stderr": outcome["stderr"][-1000:],
    }
    try:
        doc = json.loads(outcome["stdout"])
        info["parses"] = True
        info["schema_ok"] = not schema_result.validate(doc, path="$")
        steps = doc.get("steps") or []
        info["console_captured"] = bool(
            steps and steps[0].get("console")
            and "a 1 true" in steps[0].get("stdout", ""))
    except ValueError:
        pass
    return info


def _oracle_preflight(repo: str, python: str) -> Dict[str, Any]:
    script = os.path.join(repo, ORACLE_RUNNER)
    if not os.path.exists(script):
        return {"ok": False, "error": "oracle conformance runner missing",
                "summary": ""}
    outcome = _run_process([python, script], repo, 300)
    summary = ""
    for line in outcome["stdout"].splitlines():
        if line.startswith("SUMMARY "):
            summary = line.strip()
    ok = (outcome["returncode"] == 0 and "total=19" in summary
          and "passed=19" in summary and "failed=0" in summary)
    return {
        "ok": ok,
        "returncode": outcome["returncode"],
        "summary": summary,
        "stderr_tail": outcome["stderr"][-1000:],
        "wall_ms": outcome["wall_ms"],
    }


def _build_host(repo: str, host_dir: str) -> Dict[str, Any]:
    outcome = _run_process(
        ["cargo", "build", "--locked", "--offline"], host_dir, 900)
    return {
        "ok": outcome["returncode"] == 0,
        "returncode": outcome["returncode"],
        "stdout_tail": outcome["stdout"][-4000:],
        "stderr_tail": outcome["stderr"][-4000:],
        "wall_ms": outcome["wall_ms"],
    }


def _write_reports(report: Dict[str, Any], output_dir: str) -> Tuple[str, str]:
    os.makedirs(output_dir, exist_ok=True)
    json_path = os.path.join(output_dir, "last_run.json")
    txt_path = os.path.join(output_dir, "last_run.txt")
    with open(json_path, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2, ensure_ascii=False, sort_keys=False)
        fh.write("\n")
    lines: List[str] = []
    lines.append("GKH Phase 3 conformance & security report")
    lines.append("harness: %s" % report["harness_version"])
    lines.append("generated: %s" % report["generated_at"])
    lines.append("host: %s" % (report["environment"].get("host") or "MISSING"))
    lines.append("node: %s" % report["environment"].get("node"))
    lines.append("python: %s" % report["environment"].get("python"))
    lines.append("runtimes: %s" % report["environment"].get("runtimes_dir"))
    pre = report["preflight"]
    lines.append("oracle conformance: %s (%s)"
                 % ("PASS" if pre["oracle"]["ok"] else "FAIL",
                    pre["oracle"].get("summary", "")))
    lines.append("grounded-kernel clean before/after: %s/%s"
                 % (pre["submodule_clean_before"],
                    pre["submodule_clean_after"]))
    lines.append("host build: %s" % pre.get("build", {}).get("status", "skipped"))
    lines.append("")
    totals = report["totals"]
    lines.append("TOTAL cases=%d passed=%d failed=%d pending=%d skipped=%d"
                 % (totals["total"], totals["passed"], totals["failed"],
                    totals["pending"], totals["skipped"]))
    if report.get("pending_reason"):
        lines.append("PENDING: %s" % report["pending_reason"])
    lines.append("")
    for case in report["cases"]:
        lines.append("%-5s %-7s %s" % (case["id"], case["status"].upper(),
                                       case.get("name", "")))
        for failure in case.get("failures", []):
            lines.append("        FAIL %s" % failure)
        for note in case.get("notes", []):
            lines.append("        note %s" % note)
        if case.get("artifact"):
            lines.append("        artifact %s" % case["artifact"])
    lines.append("")
    lines.append("Security results:")
    for name, audit in report.get("security_audits", {}).items():
        lines.append("- %s: %s" % (name, "PASS" if audit.get("ok") else audit.get(
            "status", "FAIL")))
        for err in audit.get("errors", []):
            lines.append("    %s" % err)
    node_probe = report.get("security_audits", {}).get("node_permission_probe")
    if node_probe:
        info = node_probe.get("network_informational")
        if info:
            lines.append("- Node permission network probe (informational): %s"
                         % info)
    lines.append("")
    lines.append("Security caveats (normative, repeated in every report):")
    for caveat in REPORT_CAVEATS.strip().split("\n"):
        lines.append("- %s" % caveat)
    lines.append("")
    if report.get("extract_vectors"):
        lines.append("Extraction vectors:")
        for vec in report["extract_vectors"]:
            status = "PASS" if not vec.get("failures") else "FAIL"
            lines.append("- %s %s: %s" % (vec.get("case"), vec.get("name"), status))
            for failure in vec.get("failures", []):
                lines.append("    %s" % failure)
        lines.append("")
    with open(txt_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")
    return json_path, txt_path


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--all", action="store_true",
                        help="run all C01-C58 cases (required)")
    parser.add_argument("--case", action="append", default=[],
                        help="run only the named case id (debug; exit code still reflects it)")
    parser.add_argument("--repo-root", default=REPO_ROOT_DEFAULT)
    parser.add_argument("--host", default=None)
    parser.add_argument("--node", default=os.environ.get("GKH_NODE", "node"))
    parser.add_argument("--python", default=os.environ.get(
        "GKH_PYTHON", "grounded-kernel/.venv/bin/python"))
    parser.add_argument("--runtimes-dir", default=None)
    parser.add_argument("--output-dir", default=REPORTS_DIR)
    parser.add_argument("--build", action="store_true",
                        help="force cargo build --locked --offline before running")
    parser.add_argument("--skip-build", action="store_true",
                        help="never build the host (use an existing binary)")
    parser.add_argument("--skip-oracle", action="store_true",
                        help="debug only: skip the Phase 2 oracle 19/19 preflight")
    parser.add_argument("--case-timeout", type=float, default=60.0)
    args = parser.parse_args(argv)

    repo = os.path.abspath(args.repo_root)
    host_dir = os.path.join(repo, "phase3", "host-rs")
    host = os.path.abspath(args.host) if args.host else os.path.join(
        host_dir, "target", "debug", "gkh-code-mode-host")
    node = _which_or_path(args.node)
    python = _which_or_path(os.path.join(repo, args.python)
                            if not os.path.isabs(args.python) else args.python)
    runtimes = os.path.abspath(
        args.runtimes_dir or os.path.join(repo, "phase3", "runtimes"))
    output_dir = os.path.abspath(args.output_dir)
    reports_tmp = os.path.join(output_dir, ".tmp")
    os.makedirs(reports_tmp, exist_ok=True)
    os.makedirs(os.path.join(output_dir, "artifacts"), exist_ok=True)
    run_id = datetime.datetime.now(datetime.timezone.utc).strftime(
        "%Y%m%dT%H%M%SZ")
    artifact_root = os.path.join(output_dir, "artifacts", run_id)

    selected = set(args.case) if args.case else set()
    if args.case and not args.all:
        all_cases = False
    else:
        all_cases = True

    ctx = Ctx()
    report: Dict[str, Any] = {
        "harness_version": HARNESS_VERSION,
        "generated_at": _utc_now(),
        "run_id": run_id,
        "environment": {
            "repo": repo,
            "host": host if os.path.exists(host) else None,
            "node": node,
            "python": python,
            "runtimes_dir": runtimes,
            "runtimes_present": os.path.isdir(runtimes),
            "schemas": {},
        },
        "preflight": {},
        "totals": {"total": 58, "passed": 0, "failed": 0, "pending": 0,
                   "skipped": 0},
        "cases": [],
        "security_audits": {},
        "extract_vectors": [],
        "pending_reason": None,
    }

    try:
        # ---- schemas -----------------------------------------------------
        schemas: Dict[str, Any] = {}
        schema_errors: List[str] = []
        for name in ("input", "result", "rpc", "extract"):
            path = os.path.join(SCHEMA_DIR, "%s.schema.json" % name)
            try:
                schemas[name] = load_schema(path)
                report["environment"]["schemas"][name] = os.path.relpath(path, repo)
            except (OSError, ValueError) as exc:
                schema_errors.append("cannot load %s schema: %s" % (name, exc))
        schema_input = Validator(schemas["input"]) if "input" in schemas else None
        schema_result = Validator(schemas["result"]) if "result" in schemas else None
        schema_extract = Validator(schemas["extract"]) if "extract" in schemas else None
        schema_rpc = Validator(schemas["rpc"]) if "rpc" in schemas else None

        case_files = sorted(glob.glob(os.path.join(CASES_DIR, "*.json")))
        input_validation: Dict[str, List[str]] = {}
        if schema_input is not None:
            for path in case_files:
                input_validation[path] = _validate_input(schema_input, path)

        # ---- preflight: git/oracle/build --------------------------------
        clean_before = _git_status(os.path.join(repo, "grounded-kernel")).strip() == ""
        oracle = {"ok": True, "summary": "skipped", "returncode": 0}
        if not args.skip_oracle:
            oracle = _oracle_preflight(repo, python) if python else {
                "ok": False, "summary": "", "error": "python runtime missing"}
        build: Dict[str, Any] = {"status": "skipped"}
        host_available = os.path.exists(host) and bool(node) and os.path.isdir(
            runtimes) and os.path.exists(os.path.join(runtimes, "js_runner.js")) \
            and os.path.exists(os.path.join(runtimes, "python_runner.py")) \
            and bool(python)
        if args.build and not args.skip_build and os.path.isdir(host_dir):
            build_result = _build_host(repo, host_dir)
            build = {"status": "pass" if build_result["ok"] else "fail"}
            build.update(build_result)
            host_available = os.path.exists(host) and host_available
        elif not os.path.exists(host) and not args.skip_build and os.path.isdir(host_dir):
            build_result = _build_host(repo, host_dir)
            build = {"status": "pass" if build_result["ok"] else "fail"}
            build.update(build_result)
            host_available = os.path.exists(host) and host_available

        report["preflight"] = {
            "oracle": oracle,
            "submodule_clean_before": clean_before,
            "submodule_clean_after": None,
            "build": build,
            "input_schema_failures": {
                os.path.basename(p): errs for p, errs in input_validation.items()
                if errs
            },
            "host_available": host_available,
            "runtimes_available": os.path.isdir(runtimes),
        }
        pending_reasons: List[str] = []
        if not os.path.exists(host):
            pending_reasons.append("host binary missing: %s" % host)
        if not node:
            pending_reasons.append("node executable missing")
        if not python:
            pending_reasons.append("python executable missing")
        if not os.path.isdir(runtimes):
            pending_reasons.append("runtimes dir missing: %s" % runtimes)
        elif not (os.path.exists(os.path.join(runtimes, "js_runner.js"))
                  and os.path.exists(os.path.join(runtimes, "python_runner.py"))):
            pending_reasons.append("runtimes files missing in %s" % runtimes)
        if schema_errors:
            pending_reasons.extend(schema_errors)

        # Force host-dependent cases to pending when any prerequisite is absent.
        host_cases_available = host_available and not schema_errors

        # ---- extraction CLI vectors (C40-C44) ---------------------------
        if host_cases_available:
            workdir = tempfile.mkdtemp(prefix="vectors-", dir=reports_tmp)
            try:
                vectors = _json_load(VECTORS_PATH).get("vectors", [])
                for vector in vectors:
                    name = vector.get("name", "vector")
                    artifact = os.path.join(
                        artifact_root, "extract",
                        "%s_%s.json" % (vector.get("case"), name))
                    outcome = _run_extract_vector(
                        host, vector, workdir, schema_extract, artifact)
                    ctx.vectors_by_case.setdefault(
                        outcome["case"], []).append(outcome)
                    report["extract_vectors"].append({
                        "case": outcome["case"], "name": name,
                        "failures": outcome["failures"],
                        "artifact": artifact,
                        "doc": outcome["doc"],
                    })
            finally:
                shutil.rmtree(workdir, ignore_errors=True)

        # ---- C49 / C52 probes (independent of host) ---------------------
        if node:
            probe_work = tempfile.mkdtemp(prefix="node-probe-", dir=reports_tmp)
            try:
                ctx.probes["C49"] = security.run_node_permission_probe(
                    node, runtimes, probe_work)
            finally:
                shutil.rmtree(probe_work, ignore_errors=True)
        ctx.probes["C52"] = security.documentation_probe(repo)

        # ---- scenarios ---------------------------------------------------
        if host_cases_available and schema_result is not None:
            workdir = tempfile.mkdtemp(prefix="scenarios-", dir=reports_tmp)
            try:
                for path in case_files:
                    cid = _case_id(path)
                    if selected and cid not in selected:
                        continue
                    artifact = os.path.join(
                        artifact_root, cid, os.path.basename(path))
                    run = _run_scenario(
                        host, node, python, runtimes, path, workdir,
                        args.case_timeout, schema_result, artifact)
                    ctx.runs.setdefault(cid, []).append(run)
            finally:
                shutil.rmtree(workdir, ignore_errors=True)
            # C53 plugin-disabled rejection.
            probe_work = tempfile.mkdtemp(prefix="plugin-probe-", dir=reports_tmp)
            try:
                ctx.probes["C53"] = _run_plugin_probe(
                    host, node, python, runtimes, probe_work)
            finally:
                shutil.rmtree(probe_work, ignore_errors=True)
            # C58 stdout purity (real run with result on stdout).
            purity_work = tempfile.mkdtemp(prefix="purity-", dir=reports_tmp)
            try:
                ctx.probes["stdout_purity"] = _run_stdout_purity(
                    host, node, python, runtimes, purity_work, schema_result)
            finally:
                shutil.rmtree(purity_work, ignore_errors=True)

        # ---- static security audits -------------------------------------
        runtime_audit = (security.runtime_static_audit(repo, runtimes)
                         if os.path.isdir(runtimes) else
                         {"ok": False, "status": "PENDING", "errors": [
                             "runtimes dir missing"]})
        host_audit = security.host_static_audit(repo)
        report["security_audits"] = {
            "runtime_source_audit": runtime_audit,
            "host_source_audit": host_audit,
            "node_permission_probe": ctx.probes.get("C49", {}),
            "host_stdout_purity_probe": ctx.probes.get("stdout_purity", {}),
        }

        # C58 aggregate probe.
        cases_valid = sum(1 for errs in input_validation.values() if not errs)
        result_invalid = sum(
            1 for runs in ctx.runs.values() for run in runs
            if run.result and any(e.startswith("result schema:")
                                  for e in run.errors))
        extract_invalid = sum(
            1 for vecs in ctx.vectors_by_case.values() for vec in vecs
            for f in vec.get("failures", []) if f.startswith("extract schema:"))
        llm_network = False
        for path in case_files:
            try:
                text = _read_tail(path, 1024 * 1024)
            except OSError:
                continue
            if re.search(r"(?i)(api[_-]?key|endpoint|base_url|model_id|openai|anthropic)", text):
                llm_network = True
        purity = ctx.probes.get("stdout_purity") or {}
        host_audit_ok = bool(host_audit.get("ok"))
        runtime_audit_ok = bool(runtime_audit.get("ok"))
        ctx.probes["C58"] = {
            "cases_inputs_valid": cases_valid,
            "cases_inputs_total": len(case_files),
            "result_invalid": result_invalid,
            "extract_invalid": extract_invalid,
            "schema_parse_failures": schema_errors,
            "llm_or_network_config_present": llm_network,
            "stdout_is_pure_result_json": bool(
                purity.get("parses") and purity.get("schema_ok")
                and purity.get("console_captured")),
            "runner_runtime_source_audit": runtime_audit_ok,
            "host_source_audit": host_audit_ok,
            "schemas_resolved": list(schemas.keys()),
            "rpc_schema_parsed": schema_rpc is not None,
        }

        # ---- per-case checks --------------------------------------------
        for cid in checks.CASE_IDS:
            if selected and cid not in selected:
                continue
            name = cid
            case_files_for_id = [_case_id(p) for p in case_files]
            idx = case_files_for_id.index(cid) if cid in case_files_for_id else None
            if idx is not None:
                name = os.path.basename(case_files[idx])[:-5]
            collector = checks.Check(cid, ctx)
            runs = ctx.runs.get(cid, [])
            status = "pass"
            pending = False
            # Host-dependent cases.
            needs_host = cid not in ("C49", "C52")
            if needs_host and not host_cases_available:
                pending = True
            elif cid == "C49" and not node:
                pending = True
            elif cid == "C52" and not ctx.probes.get("C52"):
                pending = True
            # Merge generic run failures first.
            fatal = False
            artifacts: List[str] = []
            for run in runs:
                if run.artifact:
                    artifacts.append(run.artifact)
                collector.failures.extend(
                    "%s: %s" % (run.filename, e) for e in run.errors)
                if not run.result:
                    fatal = True
            if pending:
                status = "pending"
            else:
                if not fatal:
                    func = checks.CHECKS.get(cid)
                    if func is None:
                        collector.fail("no check implementation")
                    else:
                        try:
                            func(collector, ctx)
                        except Exception:  # noqa: BLE001 - report, never hide
                            collector.fail(
                                "check crashed: %s"
                                % traceback.format_exc().splitlines()[-1])
                if collector.failures:
                    status = "fail"
            case_entry = {
                "id": cid,
                "name": name,
                "status": status,
                "failures": collector.failures,
                "notes": collector.notes,
                "artifact": artifacts[0] if artifacts else None,
                "artifacts": artifacts,
                "run_count": len(runs),
            }
            if pending:
                case_entry["pending_reason"] = "; ".join(pending_reasons) or (
                    "host-dependent scenario not available")
            report["cases"].append(case_entry)

        # Fill any unselected cases as skipped in a full report.
        reported = {c["id"] for c in report["cases"]}
        for cid in checks.CASE_IDS:
            if cid not in reported:
                report["cases"].append({
                    "id": cid, "name": cid, "status": "skipped",
                    "failures": [], "notes": [], "artifact": None,
                    "artifacts": [], "run_count": 0,
                })
        report["cases"].sort(key=lambda c: c["id"])
        for case in report["cases"]:
            key = {"pass": "passed", "fail": "failed", "pending": "pending",
                   "skipped": "skipped"}[case["status"]]
            report["totals"][key] += 1
        if report["totals"]["pending"]:
            report["pending_reason"] = "; ".join(pending_reasons) or (
                "required case(s) pending")
        if pending_reasons:
            report["pending_reason"] = "; ".join(pending_reasons)

        clean_after = _git_status(os.path.join(repo, "grounded-kernel")).strip() == ""
        report["preflight"]["submodule_clean_after"] = clean_after
        report["preflight"]["oracle"]["post_ok"] = oracle.get("ok")
        # Oracle failing or a dirty submodule is a harness/gate failure.
        if not oracle.get("ok"):
            report["totals"]["failed"] += 1
            report["cases"].append({
                "id": "PREFLIGHT_ORACLE",
                "name": "oracle_conformance_19_of_19",
                "status": "fail",
                "failures": ["oracle conformance not 19/19: %r"
                             % (oracle.get("summary") or oracle.get("error"))],
                "notes": [], "artifact": None, "artifacts": [], "run_count": 0,
            })
        if not clean_before or not clean_after:
            report["totals"]["failed"] += 1
            report["cases"].append({
                "id": "PREFLIGHT_SUBMODULE",
                "name": "grounded_kernel_submodule_clean",
                "status": "fail",
                "failures": ["grounded-kernel not clean before/after: %r/%r"
                             % (clean_before, clean_after)],
                "notes": [], "artifact": None, "artifacts": [], "run_count": 0,
            })
        if build.get("status") == "fail":
            report["totals"]["failed"] += 1
            report["cases"].append({
                "id": "PREFLIGHT_BUILD",
                "name": "cargo_build_locked_offline",
                "status": "fail",
                "failures": ["host build failed: %r" % build.get("stderr_tail")],
                "notes": [], "artifact": None, "artifacts": [], "run_count": 0,
            })

        json_path, txt_path = _write_reports(report, output_dir)
        report["report_paths"] = {"json": json_path, "text": txt_path}
        # Rewrite with report paths included (same content plus paths).
        _write_reports(report, output_dir)

        print("conformance: total=%d passed=%d failed=%d pending=%d skipped=%d"
              % (report["totals"]["total"], report["totals"]["passed"],
                 report["totals"]["failed"], report["totals"]["pending"],
                 report["totals"]["skipped"]))
        if report.get("pending_reason"):
            print("conformance: PENDING: %s" % report["pending_reason"])
        for case in report["cases"]:
            if case["status"] in ("fail", "pending"):
                print("  %s %s: %s" % (case["id"], case["status"].upper(),
                                       "; ".join(case["failures"]) or
                                       case.get("pending_reason", "")))
        print("conformance: report %s" % txt_path)
        if report["totals"]["pending"]:
            return 2
        if report["totals"]["failed"]:
            return 1
        return 0
    finally:
        shutil.rmtree(reports_tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
