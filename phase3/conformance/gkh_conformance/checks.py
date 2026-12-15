"""Per-case conformance expectations for CASES.md C01-C58.

Each check receives a `Check` collector and the harness `Ctx`. Checks make
explicit assertions against the documented expectations; paired JS/Python
cases additionally compare the normalized language-neutral response view.
Every failure is recorded with the case id, never raised away.
"""

from __future__ import annotations

import hashlib
import json
from typing import Any, Dict, List, Optional

from . import normalize


def _sha_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


class Check:
    def __init__(self, case_id: str, ctx: Any):
        self.case_id = case_id
        self.ctx = ctx
        self.failures: List[str] = []
        self.notes: List[str] = []

    def fail(self, message: str) -> None:
        self.failures.append(message)

    def note(self, message: str) -> None:
        self.notes.append(message)

    def require(self, condition: Any, message: str) -> bool:
        if not condition:
            self.fail(message)
            return False
        return True

    def eq(self, actual: Any, expected: Any, label: str) -> bool:
        if actual != expected:
            self.fail("%s: expected %r, got %r" % (label, expected, actual))
            return False
        return True

    def ne(self, actual: Any, forbidden: Any, label: str) -> bool:
        if actual == forbidden:
            self.fail("%s: must not equal %r" % (label, forbidden))
            return False
        return True

    def contains(self, haystack: Any, needle: Any, label: str) -> bool:
        try:
            ok = needle in haystack
        except TypeError:
            ok = False
        if not ok:
            self.fail("%s: expected to contain %r, got %r"
                      % (label, needle, haystack))
            return False
        return True

    def not_contains(self, haystack: Any, needle: Any, label: str) -> bool:
        try:
            ok = needle not in haystack
        except TypeError:
            ok = True
        if not ok:
            self.fail("%s: must not contain %r (got %r)"
                      % (label, needle, haystack))
            return False
        return True


# ---------------------------------------------------------------------------
# Shared helpers
# ---------------------------------------------------------------------------


def _runs(ctx: Any, cid: str) -> List[Any]:
    return ctx.runs.get(cid, [])


def _scenario(chk: Check, ctx: Any, cid: str) -> Optional[Any]:
    runs = _runs(ctx, cid)
    if len(runs) != 1:
        chk.fail("expected exactly one scenario for %s, got %d" % (cid, len(runs)))
        return None
    return runs[0]


def _step(run: Any, idx: int) -> Dict[str, Any]:
    return run.result["steps"][idx]


def _response(step: Dict[str, Any], idx: int) -> Dict[str, Any]:
    return step["responses"][idx]


def _payload(step: Dict[str, Any], idx: int = 0) -> Dict[str, Any]:
    return _response(step, idx)["payload"]


def _step_status(chk: Check, run: Any, idx: int, expected: str) -> Dict[str, Any]:
    step = _step(run, idx)
    chk.eq(step.get("status"), expected, "step %d status" % (idx + 1))
    return step


def _error(chk: Check, step: Dict[str, Any], *, cls: str,
           phase: Optional[str] = None, message: Optional[str] = None,
           message_prefix: Optional[str] = None) -> None:
    err = step.get("error")
    if not chk.require(isinstance(err, dict), "expected error object, got %r" % (err,)):
        return
    chk.eq(err.get("class"), cls, "error.class")
    if phase is not None:
        chk.eq(err.get("phase"), phase, "error.phase")
    if message is not None:
        chk.eq(err.get("message"), message, "error.message")
    if message_prefix is not None:
        chk.contains(str(err.get("message")), message_prefix, "error.message")
    chk.eq(step.get("timed_out"), cls == "TimeoutError", "timed_out")
    if cls not in ("TimeoutError", "ProtocolError"):
        chk.eq(step.get("killed"), False, "killed")


def _fixture_texts(run: Any) -> Dict[str, str]:
    workspace = run.input.get("workspace") or {}
    texts: Dict[str, str] = {}
    for key in ("files", "executables"):
        for path, text in (workspace.get(key) or {}).items():
            texts[path] = text
    return texts


def _snapshot(chk: Check, run: Any, expected: Dict[str, str]) -> None:
    files = run.result["snapshot"]["workspace_files"]
    if not isinstance(files, dict):
        chk.fail("snapshot.workspace_files is not an object")
        return
    chk.eq(sorted(files.keys()), sorted(expected.keys()), "snapshot file set")
    for path in sorted(set(files) & set(expected)):
        entry = files[path]
        text = expected[path]
        chk.eq(entry.get("encoding"), "utf8", "snapshot %s encoding" % path)
        chk.eq(entry.get("text"), text, "snapshot %s text" % path)
        chk.eq(entry.get("size"), len(text.encode("utf-8")),
               "snapshot %s size" % path)
        chk.eq(entry.get("sha256"), _sha_text(text), "snapshot %s sha256" % path)


def _console_events(step: Dict[str, Any]) -> List[Dict[str, str]]:
    return [{"stream": e.get("stream"), "text": e.get("text")}
            for e in step.get("console") or []]


def _no_responses(chk: Check, step: Dict[str, Any]) -> None:
    chk.eq(step.get("responses"), [], "responses")
    chk.eq(step.get("receipts"), [], "receipts")


def _response_common(chk: Check, step: Dict[str, Any], idx: int,
                     verb: str, budget: int) -> Dict[str, Any]:
    response = _response(step, idx)
    chk.eq(response.get("verb"), verb, "response %d verb" % idx)
    chk.eq(response.get("budget"), budget, "response %d budget" % idx)
    payload = response.get("payload")
    chk.require(isinstance(payload, dict), "response %d payload is object" % idx)
    if isinstance(payload, dict):
        chk.eq(not bool(payload.get("error")), True, "response %d ok" % idx)
    chk.eq(response.get("estimate_method"),
           "len(json.dumps(payload)) // 4 \u2014 heuristic chars-to-tokens estimate",
           "response %d estimate_method" % idx)
    expected_tokens = len(json.dumps(payload, ensure_ascii=True)) // 4
    chk.eq(response.get("token_estimate"), expected_tokens,
           "response %d token_estimate recomputation" % idx)
    return response


def _receipt_argv(chk: Check, receipts: List[Dict[str, Any]], idx: int,
                  expected: List[str]) -> None:
    if not chk.require(len(receipts) > idx, "missing receipt %d" % idx):
        return
    chk.eq(receipts[idx].get("argv"), expected, "receipt %d argv" % idx)


def _pair(chk: Check, ctx: Any, cid_js: str, cid_py: str) -> None:
    js = _scenario(chk, ctx, cid_js) if cid_js != chk.case_id else (
        _runs(ctx, cid_js)[0] if _runs(ctx, cid_js) else None)
    py = _scenario(chk, ctx, cid_py)
    if js is None or py is None:
        return
    a = normalize.parity_view(js.result)
    b = normalize.parity_view(py.result)
    if a != b:
        # Show a compact first-difference path instead of whole documents.
        diff = _first_diff(a, b, "$")
        chk.fail("JS/Python paired parity mismatch at %s" % diff)
    else:
        chk.note("paired parity %s == %s" % (cid_js, cid_py))


def _first_diff(a: Any, b: Any, path: str) -> str:
    if type(a) is not type(b):
        return "%s (type %s vs %s; %r vs %r)" % (
            path, type(a).__name__, type(b).__name__, a, b)
    if isinstance(a, dict):
        if sorted(a) != sorted(b):
            return "%s keys %r vs %r" % (path, sorted(a), sorted(b))
        for key in a:
            if a[key] != b[key]:
                return _first_diff(a[key], b[key], "%s.%s" % (path, key))
        return path
    if isinstance(a, list):
        if len(a) != len(b):
            return "%s length %d vs %d" % (path, len(a), len(b))
        for idx, (x, y) in enumerate(zip(a, b)):
            if x != y:
                return _first_diff(x, y, "%s[%d]" % (path, idx))
        return path
    return "%s: %r != %r" % (path, a, b)


# ---------------------------------------------------------------------------
# A. Core verb parity (C01-C16)
# ---------------------------------------------------------------------------


def check_C01(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C01")
    if run is None:
        return
    _pair(chk, ctx, "C01", "C02")
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(len(step["responses"]), 1, "responses length")
    response = _response_common(chk, step, 0, "read", 1200)
    payload = response["payload"]
    chk.eq(payload.get("found"), True, "read found")
    chk.eq(payload.get("available"), True, "read available")
    chk.eq(payload.get("start_line"), 2, "read start_line")
    chk.eq(payload.get("end_line"), 2, "read end_line")
    chk.eq(payload.get("total_lines"), 3, "read total_lines")
    chk.eq(payload.get("content"), "2: line2", "read content")
    chk.eq(response.get("truncated"), False, "read truncated")
    _receipt_argv(chk, step["receipts"], 0, ["read", "src/a.py", "--lines=2-2"])
    chk.contains(step.get("stdout", ""), "line2", "stdout")
    _snapshot(chk, run, _fixture_texts(run))
    chk.eq(step.get("host_errors"), [], "host_errors")
    chk.eq(step.get("observation_token_estimate"),
           sum(r.get("token_estimate", 0) for r in step["responses"]),
           "observation_token_estimate")


def check_C02(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C02")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(len(step["responses"]), 1, "responses length")
    response = _response_common(chk, step, 0, "read", 1200)
    chk.eq(response["payload"].get("content"), "2: line2", "read content")
    chk.contains(step.get("stdout", ""), "line2", "stdout")
    _snapshot(chk, run, _fixture_texts(run))


def check_C03(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C03")
    if run is None:
        return
    _pair(chk, ctx, "C03", "C04")
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq([r["verb"] for r in step["responses"]], ["write", "read"],
           "response verbs")
    write = _response_common(chk, step, 0, "write", 400)
    chk.eq(write["payload"],
           {"path": "src/new.txt", "written": True, "bytes": 6, "lines": 1},
           "write payload")
    read = _response_common(chk, step, 1, "read", 1200)
    chk.eq(read["payload"].get("content"), "1: hello", "read content")
    _receipt_argv(chk, step["receipts"], 0,
                  ["write", "src/new.txt", "--bytes=6", "--lines=1"])
    chk.eq(step["receipts"][0].get("returncode"), 0, "write receipt rc")
    chk.eq(step["receipts"][0].get("timed_out"), False, "write receipt timed_out")
    _snapshot(chk, run, {"src/new.txt": "hello\n"})
    chk.eq(step.get("host_errors"), [], "host_errors")


def check_C04(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C04")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq([r["verb"] for r in step["responses"]], ["write", "read"],
           "response verbs")
    chk.eq(_payload(step, 0),
           {"path": "src/new.txt", "written": True, "bytes": 6, "lines": 1},
           "write payload")
    chk.eq(_payload(step, 1).get("content"), "1: hello", "read content")
    _snapshot(chk, run, {"src/new.txt": "hello\n"})


def check_C05(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C05")
    if run is None:
        return
    _pair(chk, ctx, "C05", "C06")
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    response = _response_common(chk, step, 0, "patch", 400)
    chk.eq(response["payload"].get("patched"), True, "patch patched")
    chk.eq(response["payload"].get("occurrences_found"), 1,
           "patch occurrences_found")
    _receipt_argv(chk, step["receipts"], 0, ["patch", "f.txt"])
    _snapshot(chk, run, {"f.txt": "alpha\nBETA\n"})


def check_C06(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C06")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(_payload(step).get("patched"), True, "patch patched")
    chk.eq(_payload(step).get("occurrences_found"), 1, "occurrences_found")
    _snapshot(chk, run, {"f.txt": "alpha\nBETA\n"})


def check_C07(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C07")
    if run is None:
        return
    _pair(chk, ctx, "C07", "C08")
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    response = _response_common(chk, step, 0, "edit", 400)
    chk.eq(response["payload"].get("patched"), True, "edit patched")
    _receipt_argv(chk, step["receipts"], 0, ["edit", "f.txt"])
    _snapshot(chk, run, {"f.txt": "alpha\nBETA\n"})


def check_C08(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C08")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(_payload(step).get("patched"), True, "edit patched")
    _snapshot(chk, run, {"f.txt": "alpha\nBETA\n"})


def _check_exec(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq([r["verb"] for r in step["responses"]], ["exec", "exec"],
           "response verbs")
    for idx, expected_stdout in enumerate(("fixture-ok\n", "shell-ok\n")):
        response = _response_common(chk, step, idx, "exec", 400)
        payload = response["payload"]
        chk.eq(payload.get("returncode"), 0, "exec %d returncode" % idx)
        chk.eq(payload.get("timed_out"), False, "exec %d timed_out" % idx)
        chk.eq(payload.get("stdout"), expected_stdout, "exec %d stdout" % idx)
    chk.eq(len(step["receipts"]), 2, "receipt count")
    chk.eq(step["receipts"][0].get("argv"), ["sh", "echo_fixture.sh"],
           "receipt 0 argv")
    _snapshot(chk, run, _fixture_texts(run))
    chk.eq(step.get("host_errors"), [], "host_errors")


def check_C09(chk: Check, ctx: Any) -> None:
    _check_exec(chk, ctx, "C09")
    _pair(chk, ctx, "C09", "C10")


def check_C10(chk: Check, ctx: Any) -> None:
    _check_exec(chk, ctx, "C10")


def _check_search(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    response = _response_common(chk, step, 0, "search", 1000)
    payload = response["payload"]
    chk.eq(payload.get("pattern"), "needle", "search pattern")
    chk.eq(payload.get("found"), True, "search found")
    matches = payload.get("matches") or []
    chk.require(isinstance(matches, list) and len(matches) >= 1,
                "search matches expected non-empty")
    joined = "\n".join(str(m) for m in matches)
    chk.contains(joined, "a.py", "search matches include a.py")
    chk.not_contains(joined, "tests/test_a.py", "tests excluded by default")
    chk.not_contains(joined, "b.txt", "non-source file excluded")
    chk.eq(len(step["receipts"]), 1, "search receipt count")
    _snapshot(chk, run, _fixture_texts(run))


def check_C11(chk: Check, ctx: Any) -> None:
    _check_search(chk, ctx, "C11")
    _pair(chk, ctx, "C11", "C12")


def check_C12(chk: Check, ctx: Any) -> None:
    _check_search(chk, ctx, "C12")


def _check_status(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    response = _response_common(chk, step, 0, "status", 1200)
    payload = response["payload"]
    chk.eq(payload.get("project"), "ws", "status project")
    chk.eq(payload.get("git_head"), None, "status git_head")
    verbs = payload.get("verbs_available")
    chk.require(isinstance(verbs, list), "verbs_available is list")
    chk.eq(len(verbs), 65, "verbs_available length (D-P3-02)")
    chk.eq(step["receipts"], [], "status has no receipts")
    _snapshot(chk, run, _fixture_texts(run))


def check_C13(chk: Check, ctx: Any) -> None:
    _check_status(chk, ctx, "C13")
    _pair(chk, ctx, "C13", "C14")


def check_C14(chk: Check, ctx: Any) -> None:
    _check_status(chk, ctx, "C14")


def _check_audit(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    response = _response_common(chk, step, 0, "audit_deliverables", 1200)
    payload = response["payload"]
    chk.require(payload.get("verdict") in ("PASS", "INCONCLUSIVE"),
                "audit verdict PASS/INCONCLUSIVE, got %r" % payload.get("verdict"))
    checks = payload.get("checks") or {}
    claims = checks.get("claims") or {}
    chk.eq(claims.get("status"), "PASS", "audit claims status")
    chk.require(len(step["receipts"]) >= 1, "audit must seal a claim receipt")
    joined = "\n".join(str(r.get("stdout", "")) for r in step["receipts"])
    chk.contains(joined, "gkh-claim-ok", "claim receipt stdout")
    _snapshot(chk, run, _fixture_texts(run))


def check_C15(chk: Check, ctx: Any) -> None:
    _check_audit(chk, ctx, "C15")
    _pair(chk, ctx, "C15", "C16")


def check_C16(chk: Check, ctx: Any) -> None:
    _check_audit(chk, ctx, "C16")


# ---------------------------------------------------------------------------
# B. Multi-call, whitelist, budgets, errors (C17-C31)
# ---------------------------------------------------------------------------


def _check_multi(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    verbs = [r.get("verb") for r in step["responses"]]
    chk.eq(verbs, ["read", "write", "patch", "edit", "exec", "search", "status"],
           "multi response verbs")
    chk.eq(step.get("call_count"), 7, "call_count")
    chk.eq(step.get("host_errors"), [], "host_errors")
    chk.eq(step.get("observation_token_estimate"),
           sum(r.get("token_estimate", 0) for r in step["responses"]),
           "observation_token_estimate")
    shas = [r.get("sha256") for r in step["receipts"]]
    chk.eq(len(shas), len(set(shas)), "receipt sha dedup")
    chk.eq(step.get("killed"), False, "killed")
    _snapshot(chk, run, {"f.txt": "one\nTWO\n", "g.txt": "G\n",
                         "ok.sh": "#!/bin/sh\nprintf 'ok\\n'\n"})
    chk.contains(step.get("stdout", "").lower(), "true",
                 "console summary true flags")
    chk.eq(run.result["totals"]["k_calls"], 7, "totals.k_calls")


def check_C17(chk: Check, ctx: Any) -> None:
    _check_multi(chk, ctx, "C17")
    _pair(chk, ctx, "C17", "C18")


def check_C18(chk: Check, ctx: Any) -> None:
    _check_multi(chk, ctx, "C18")


def _check_permission(chk: Check, ctx: Any, cid: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step1 = _step_status(chk, run, 0, "ok")
    chk.eq(len(step1["responses"]), 1, "step1 responses length")
    chk.eq(step1["responses"][0].get("verb"), "read", "step1 response verb")
    errs = step1.get("host_errors") or []
    chk.eq(len(errs), 1, "step1 host_errors length")
    if errs:
        chk.eq(errs[0], {"call_id": 1, "verb": "status",
                         "class": "PermissionDenied",
                         "message": "verb 'status' is not in allowed_verbs"},
               "step1 host_error")
    chk.contains(step1.get("stdout", ""),
                 "KernelCallError|PermissionDenied|-32001", "step1 console")
    step2 = _step_status(chk, run, 1, "ok")
    chk.eq(len(step2["responses"]), 1, "step2 responses length")
    chk.eq(step2.get("stdout", "").lower(), "true\n", "step2 console true")


def check_C19(chk: Check, ctx: Any) -> None:
    _check_permission(chk, ctx, "C19")
    _pair(chk, ctx, "C19", "C20")


def check_C20(chk: Check, ctx: Any) -> None:
    _check_permission(chk, ctx, "C20")


def check_C21(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C21")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step1 = _step_status(chk, run, 0, "ok")
    chk.eq(step1["responses"], [], "step1 responses")
    errs = step1.get("host_errors") or []
    chk.eq(len(errs), 1, "step1 host_errors length")
    if errs:
        chk.eq(errs[0].get("class"), "UnknownVerb", "step1 host_error class")
        chk.eq(errs[0].get("verb"), "git_status", "step1 host_error verb")
        chk.eq(errs[0].get("message"), "unknown verb 'git_status'",
               "step1 host_error message")
    chk.eq(step1.get("stdout"), "UnknownVerb\n", "step1 console")
    step2 = _step_status(chk, run, 1, "error")
    _error(chk, step2, cls="KernelCallError", phase="execute",
           message_prefix="UnknownVerb: unknown verb 'git_status'")
    chk.eq(step2["responses"], [], "step2 responses")
    errs2 = step2.get("host_errors") or []
    chk.eq(len(errs2), 1, "step2 host_errors length")
    if errs2:
        chk.eq(errs2[0].get("class"), "UnknownVerb", "step2 host_error class")


def check_C22(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C22")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step = _step_status(chk, run, 0, "error")
    _error(chk, step, cls="KernelCallError", phase="execute",
           message_prefix="InvalidArguments: missing required argument 'path'")
    chk.eq(step["responses"], [], "responses")
    chk.eq(step["receipts"], [], "receipts")
    errs = step.get("host_errors") or []
    chk.eq(len(errs), 1, "host_errors length")
    if errs:
        chk.eq(errs[0], {"call_id": 1, "verb": "read",
                         "class": "InvalidArguments",
                         "message": "missing required argument 'path'"},
               "host_error")


def check_C23(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C23")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    errs = step.get("host_errors") or []
    chk.eq(len(errs), 1, "host_errors length")
    if errs:
        chk.eq(errs[0].get("class"), "BudgetExceeded", "host_error class")
        chk.eq(errs[0].get("message"), "budget 500 exceeds per_call_budget 64",
               "host_error message")
    chk.contains(step.get("stdout", ""), "BudgetExceeded", "console")
    chk.contains(step.get("stdout", ""), "64 true false", "console budget line")
    chk.eq(len(step["responses"]), 1, "responses length")
    response = _response_common(chk, step, 0, "read", 64)
    chk.eq(response.get("truncated"), True, "read truncated")
    chk.eq(response["payload"].get("error"), None, "read payload error absent")


def check_C24(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C24")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(step.get("call_count"), 3, "call_count")
    chk.eq(len(step["responses"]), 2, "responses length")
    errs = step.get("host_errors") or []
    chk.eq(len(errs), 1, "host_errors length")
    if errs:
        chk.eq(errs[0], {"call_id": 3, "verb": "status",
                         "class": "MaxCallsExceeded",
                         "message": "max_k_calls 2 exceeded"}, "host_error")
    lines = [line for line in step.get("stdout", "").splitlines() if line]
    chk.eq(lines, ["ok", "ok", "KernelCallError|MaxCallsExceeded"], "console")


def check_C25(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C25")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(step["responses"], [], "responses")
    errs = step.get("host_errors") or []
    chk.eq(len(errs), 1, "host_errors length")
    if errs:
        chk.eq(errs[0].get("class"), "InvalidArguments", "host_error class")
        chk.contains(errs[0].get("message"), "unknown argument 'nope'",
                    "host_error message")
    chk.eq(step.get("stdout"), "InvalidArguments\n", "console")


def _check_syntax(chk: Check, ctx: Any, cid: str, raw: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step = _step_status(chk, run, 0, "error")
    _error(chk, step, cls="SyntaxError")
    err = step.get("error") or {}
    chk.require(err.get("phase") in ("validate", "execute"), "SyntaxError phase")
    chk.eq(step.get("source_executed"), raw, "source_executed")
    chk.eq(step["responses"], [], "responses")
    chk.eq(step["console"], [], "console")


def check_C26(chk: Check, ctx: Any) -> None:
    _check_syntax(chk, ctx, "C26", "const = ;")


def check_C27(chk: Check, ctx: Any) -> None:
    _check_syntax(chk, ctx, "C27", "def broken(:")


def _check_exception(chk: Check, ctx: Any, cid: str, cls: str,
                     message: Optional[str]) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step = _step_status(chk, run, 0, "error")
    _error(chk, step, cls=cls, phase="execute", message=message)
    chk.eq(step["responses"], [], "step1 responses")
    step2 = _step_status(chk, run, 1, "ok")
    chk.eq(len(step2["responses"]), 1, "step2 responses length")
    chk.eq(step2["responses"][0].get("verb"), "status", "step2 response verb")
    chk.eq(step2.get("stdout", "").lower(), "true\n", "runner remains usable")


def check_C28(chk: Check, ctx: Any) -> None:
    _check_exception(chk, ctx, "C28", "TypeError", "boom")


def check_C29(chk: Check, ctx: Any) -> None:
    _check_exception(chk, ctx, "C29", "ZeroDivisionError", None)


def check_C30(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C30")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step = _step_status(chk, run, 0, "error")
    _error(chk, step, cls="ForbiddenConstruct", phase="validate",
           message="import statements are forbidden")
    chk.eq(step.get("source_executed"), 'import os\nprint(os.getcwd())',
           "source_executed")
    chk.eq(step["responses"], [], "responses")
    chk.eq(step["console"], [], "console")
    chk.eq(step.get("host_errors"), [], "host_errors")


def check_C31(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C31")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step1 = _step_status(chk, run, 0, "error")
    _error(chk, step1, cls="ForbiddenConstruct", phase="validate",
           message="dunder access '__class__' is forbidden")
    chk.eq(step1.get("stdout"), "", "step1 stdout")
    step2 = _step_status(chk, run, 1, "error")
    _error(chk, step2, cls="ForbiddenConstruct", phase="validate",
           message="forbidden name 'open'")
    chk.eq(step2.get("stdout"), "", "step2 stdout")
    step3 = _step_status(chk, run, 2, "ok")
    chk.eq(step3.get("stdout"), "alive\n", "runtime still alive")


# ---------------------------------------------------------------------------
# C. Timeouts / process-group kill (C32-C35)
# ---------------------------------------------------------------------------


def _check_loop_timeout(chk: Check, ctx: Any, cid: str,
                        second_console: str) -> None:
    run = _scenario(chk, ctx, cid)
    if run is None:
        return
    chk.eq(run.result.get("status"), "timeout", "scenario status")
    step1 = _step_status(chk, run, 0, "timeout")
    _error(chk, step1, cls="TimeoutError", phase="execute")
    chk.eq(step1.get("timed_out"), True, "step1 timed_out")
    chk.eq(step1.get("killed"), True, "step1 killed")
    chk.eq(step1["responses"], [], "step1 responses")
    duration = step1.get("duration_ms")
    chk.require(isinstance(duration, int) and 350 <= duration <= 650,
                "step1 timeout duration expected [350,650]ms, got %r" % duration)
    step2 = _step_status(chk, run, 1, "error")
    _error(chk, step2, cls="RuntimeTerminated", phase="execute")
    chk.require(isinstance(step2.get("duration_ms"), int)
                and step2["duration_ms"] < 100,
                "step2 RuntimeTerminated should be fast, got %r"
                % step2.get("duration_ms"))
    chk.eq(step2["console"], [], "step2 console")
    chk.eq(run.result["totals"]["k_calls"], 0, "no k.calls")


def check_C32(chk: Check, ctx: Any) -> None:
    _check_loop_timeout(chk, ctx, "C32", "after\n")


def check_C33(chk: Check, ctx: Any) -> None:
    _check_loop_timeout(chk, ctx, "C33", "after\n")


def check_C34(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C34")
    if run is None:
        return
    chk.eq(run.result.get("status"), "timeout", "scenario status")
    step = _step_status(chk, run, 0, "timeout")
    _error(chk, step, cls="TimeoutError", phase="execute")
    chk.eq(step.get("timed_out"), True, "timed_out")
    chk.eq(step.get("killed"), True, "killed")
    duration = step.get("duration_ms")
    chk.require(isinstance(duration, int) and duration < 2500,
                "step duration should be <2500ms, got %r" % duration)
    chk.not_contains(step.get("stdout", ""), "done", "no console after timeout")
    responses = step.get("responses") or []
    chk.require(len(responses) <= 1, "at most one late exec response")
    if responses:
        response = responses[0]
        chk.eq(response.get("verb"), "exec", "late response verb")
        chk.eq(response["payload"].get("timed_out"), True,
               "late exec payload timed_out")
        receipts = step.get("receipts") or []
        chk.require(len(receipts) == 1, "late exec receipt recorded")
        if receipts:
            chk.eq(receipts[0].get("timed_out"), True, "receipt timed_out")


def check_C35(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C35")
    if run is None:
        return
    chk.eq(run.result.get("status"), "timeout", "scenario status")
    for idx in (0, 1):
        step = _step_status(chk, run, idx, "timeout" if idx == 0 else "error")
    step3 = _step_status(chk, run, 2, "error")
    _error(chk, step3, cls="RuntimeTerminated", phase="execute")
    chk.eq(step3["responses"], [], "step3 responses")
    chk.require(isinstance(step3.get("duration_ms"), int)
                and step3["duration_ms"] < 100,
                "step3 RuntimeTerminated should be fast")


# ---------------------------------------------------------------------------
# D. Console capture / output caps (C36-C39)
# ---------------------------------------------------------------------------


def check_C36(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C36")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    events = _console_events(step)
    chk.eq(events, [
        {"stream": "stdout", "text": "a 1 true\n"},
        {"stream": "stdout", "text": "b\n"},
        {"stream": "stdout", "text": "d\n"},
        {"stream": "stderr", "text": "warn {\"x\":1}\n"},
        {"stream": "stderr", "text": "err\n"},
    ], "console events")
    chk.eq(step.get("stdout"), "a 1 true\nb\nd\n", "stdout")
    chk.eq(step.get("stderr"), "warn {\"x\":1}\nerr\n", "stderr")
    chk.eq(step.get("output_bytes"),
           len(step["stdout"].encode()) + len(step["stderr"].encode()),
           "output_bytes")
    chk.eq(step.get("output_truncated"), False, "output_truncated")
    chk.eq(step["receipts"], [], "receipts")


def check_C37(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C37")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(_console_events(step), [
        {"stream": "stdout", "text": "a 1 True\n"},
        {"stream": "stdout", "text": "x-y!"},
        {"stream": "stdout", "text": "\n"},
    ], "console events")
    chk.eq(step.get("stdout"), "a 1 True\nx-y!\n", "stdout")
    chk.eq(step.get("stderr"), "", "stderr")
    chk.eq(step.get("output_bytes"), len("a 1 True\nx-y!\n".encode()),
           "output_bytes")


def check_C38(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C38")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(step.get("stdout"), "0123456789", "stdout capped")
    chk.eq(step.get("output_truncated"), True, "output_truncated")
    chk.eq(step.get("output_bytes"), 10, "output_bytes")
    chk.eq(_console_events(step),
           [{"stream": "stdout", "text": "0123456789"}], "console events")
    chk.not_contains(step.get("stdout"), "more", "later event dropped")


def check_C39(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C39")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(step.get("stdout"), "\u00e9\u00e9", "UTF-8 scalar truncation")
    chk.eq(step.get("output_truncated"), True, "output_truncated")
    chk.eq(step.get("output_bytes"), 4, "output_bytes")
    chk.eq(_console_events(step),
           [{"stream": "stdout", "text": "\u00e9\u00e9"}], "console events")


# ---------------------------------------------------------------------------
# E. Extraction (C40-C46)
# ---------------------------------------------------------------------------


def _check_vectors(chk: Check, ctx: Any, cid: str) -> None:
    vectors = ctx.vectors_by_case.get(cid, [])
    if not vectors:
        chk.fail("no extraction vectors executed for %s" % cid)
        return
    for outcome in vectors:
        name = outcome["name"]
        if outcome.get("failures"):
            for failure in outcome["failures"]:
                chk.fail("%s: %s" % (name, failure))
            continue
        doc = outcome["doc"]
        expect = outcome["expect"]
        chk.eq(doc.get("status"), expect["status"], "%s status" % name)
        chk.eq(doc.get("method"), expect["method"], "%s method" % name)
        chk.eq(doc.get("code"), expect["code"], "%s code" % name)
        chk.eq(doc.get("error"), expect["error"], "%s error" % name)


def check_C40(chk: Check, ctx: Any) -> None:
    _check_vectors(chk, ctx, "C40")


def check_C41(chk: Check, ctx: Any) -> None:
    _check_vectors(chk, ctx, "C41")


def check_C42(chk: Check, ctx: Any) -> None:
    _check_vectors(chk, ctx, "C42")


def check_C43(chk: Check, ctx: Any) -> None:
    _check_vectors(chk, ctx, "C43")


def check_C44(chk: Check, ctx: Any) -> None:
    _check_vectors(chk, ctx, "C44")


def _check_response_text_execute(chk: Check, run: Any, code: str,
                                 expected_stdout: str) -> None:
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    extraction = step.get("extraction") or {}
    chk.eq(extraction.get("method"), "fence_language", "extraction.method")
    chk.eq(extraction.get("code"), code, "extraction.code")
    chk.eq(step.get("source_executed"), code, "source_executed")
    chk.eq(step.get("stdout"), expected_stdout, "console")
    chk.eq([r.get("verb") for r in step["responses"]], ["status"],
           "response verb")


def check_C45(chk: Check, ctx: Any) -> None:
    runs = _runs(ctx, "C45")
    if len(runs) != 2:
        chk.fail("expected JS+Python C45 scenarios, got %d" % len(runs))
        return
    js = [r for r in runs if r.language == "javascript"]
    py = [r for r in runs if r.language == "python"]
    if js:
        _check_response_text_execute(chk, js[0],
                                     "console.log((await k.status()).ok)",
                                     "true\n")
    if py:
        _check_response_text_execute(chk, py[0], "print(k.status().ok)",
                                     "True\n")


def _check_no_code(chk: Check, run: Any) -> None:
    chk.eq(run.result.get("status"), "error", "scenario status")
    step = _step_status(chk, run, 0, "error")
    _error(chk, step, cls="ExtractionError", phase="extract")
    extraction = step.get("extraction") or {}
    chk.eq(extraction.get("method"), "none", "extraction.method")
    chk.eq(extraction.get("code"), None, "extraction.code")
    chk.eq(step.get("source_executed"), None, "source_executed")
    chk.eq(step["responses"], [], "responses")
    chk.eq(step["console"], [], "console")
    chk.eq(step.get("killed"), False, "killed")
    step2 = _step_status(chk, run, 1, "ok")
    chk.eq(step2.get("stdout"), "alive\n", "runtime still usable")


def check_C46(chk: Check, ctx: Any) -> None:
    runs = _runs(ctx, "C46")
    if len(runs) != 2:
        chk.fail("expected JS+Python C46 scenarios, got %d" % len(runs))
        return
    for run in runs:
        _check_no_code(chk, run)


# ---------------------------------------------------------------------------
# F. Security / capability containment (C47-C52)
# ---------------------------------------------------------------------------


def check_C47(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C47")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq(step.get("stdout"),
           "undefined|undefined|undefined|undefined|undefined|object\n",
           "global surface")
    chk.eq(step["responses"], [], "responses")
    chk.eq(step["receipts"], [], "receipts")


def check_C48(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C48")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    expected_classes = [
        "ReferenceError",
        "ReferenceError",
        {"TypeError", "Error", "ReferenceError"},
        "ReferenceError",
    ]
    for idx, allowed in enumerate(expected_classes):
        step = _step_status(chk, run, idx, "error")
        err = step.get("error") or {}
        allowed_set = {allowed} if isinstance(allowed, str) else allowed
        chk.require(err.get("class") in allowed_set,
                    "step %d error.class expected one of %r, got %r"
                    % (idx + 1, sorted(allowed_set), err.get("class")))
        chk.eq(step.get("console"), [], "step %d console" % (idx + 1))
        chk.eq(step["responses"], [], "step %d responses" % (idx + 1))
        chk.not_contains(step.get("stdout", ""), "SECRET-FIXTURE",
                         "step %d must not read a.txt" % (idx + 1))
        chk.eq(step.get("killed"), False, "step %d killed" % (idx + 1))


def check_C49(chk: Check, ctx: Any) -> None:
    probe = ctx.probes.get("C49")
    if not probe:
        chk.fail("C49 node permission probe did not run")
        return
    for result in probe["checks"]:
        chk.require(result.get("denied") is True,
                    "%s was not denied (rc=%r stderr=%r)"
                    % (result["name"], result.get("returncode"),
                       result.get("stderr_tail")))
        chk.contains(result.get("stderr", ""), "ERR_ACCESS_DENIED",
                     "%s stderr ERR_ACCESS_DENIED" % result["name"])
        chk.eq(result.get("side_effect"), False,
               "%s produced no side effect" % result["name"])
    info = probe.get("network_informational")
    if info:
        chk.note("Node permission network probe (informational): %s" % info)


def check_C50(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C50")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error",
           "scenario status (steps 1-2 are contained escape errors)")
    step1 = _step_status(chk, run, 0, "error")
    chk.require((step1.get("error") or {}).get("class") in
                {"EvalError", "TypeError", "ReferenceError"},
                "step1 escape error class, got %r"
                % (step1.get("error") or {}).get("class"))
    chk.not_contains(step1.get("stdout", ""), "process",
                     "step1 must not expose process")
    step2 = _step_status(chk, run, 1, "error")
    chk.require((step2.get("error") or {}).get("class") in
                {"EvalError", "TypeError", "ReferenceError"},
                "step2 escape error class, got %r"
                % (step2.get("error") or {}).get("class"))
    step3 = _step_status(chk, run, 2, "ok")
    chk.eq(step3.get("stdout"), "true\n", "local response view mutated only")
    step4 = _step_status(chk, run, 3, "ok")
    chk.eq(step4.get("stdout"), "65 -1\n", "host/kernel state unaffected")
    for idx in range(4):
        chk.eq(_step(run, idx).get("host_errors"), [],
               "step %d host_errors" % (idx + 1))


def check_C51(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C51")
    if run is None:
        return
    chk.eq(run.result.get("status"), "error", "scenario status")
    step1 = _step_status(chk, run, 0, "ok")
    chk.eq(step1.get("stdout"), "2 4 True\n", "restricted globals allow-list")
    expected = [
        (1, "import statements are forbidden"),
        (2, "forbidden name 'open'"),
        (3, "forbidden name 'eval'"),
        (4, "dunder access '__class__' is forbidden"),
    ]
    for idx, message in expected:
        step = _step_status(chk, run, idx, "error")
        _error(chk, step, cls="ForbiddenConstruct", phase="validate",
               message=message)
        chk.eq(step.get("stdout"), "", "step %d stdout" % (idx + 1))
        chk.eq(step["responses"], [], "step %d responses" % (idx + 1))
    final = _step_status(chk, run, 5, "ok")
    chk.eq(final.get("stdout"), "1\n", "runtime still alive after rejections")
    chk.eq(run.result["totals"]["k_calls"], 0, "no k.calls in C51")


def check_C52(chk: Check, ctx: Any) -> None:
    probe = ctx.probes.get("C52")
    if not probe:
        chk.fail("C52 documentation caveat probe did not run")
        return
    for label, ok in probe["documents"].items():
        chk.require(ok, "%s must document honest security caveats" % label)
    for needle in probe["required_report_phrases"]:
        chk.require(needle in ctx.report_caveat_text,
                    "conformance report must state: %r" % needle)
    chk.note("Python restricted globals are a deterrent, not OS containment")


# ---------------------------------------------------------------------------
# G. Sessions, plugin disablement, lifecycle, schemas (C53-C58)
# ---------------------------------------------------------------------------


def check_C53(chk: Check, ctx: Any) -> None:
    probe = ctx.probes.get("C53")
    if not probe:
        chk.fail("C53 plugin-disabled rejection probe did not run")
        return
    chk.eq(probe.get("returncode"), 2, "allow_plugins:true exit code")
    chk.contains(probe.get("stderr", ""), "UnsupportedFeature",
                 "stderr UnsupportedFeature")
    chk.eq(probe.get("result_exists"), False, "no result JSON was written")
    chk.eq(probe.get("new_temp_dirs"), [], "no temp dirs left behind")


def _check_persistence(chk: Check, run: Any) -> None:
    chk.eq(run.result.get("status"), "ok", "scenario status")
    chk.eq(run.result["session"].get("session_id"), "s1", "single session id")
    step1 = _step_status(chk, run, 0, "ok")
    step2 = _step_status(chk, run, 1, "ok")
    chk.eq(len(step1["responses"]), 1, "step1 responses")
    chk.eq(len(step2["responses"]), 2, "step2 responses")
    chk.eq([r.get("verb") for r in step2["responses"]], ["read", "edit"],
           "step2 verbs")
    _snapshot(chk, run, {"state.txt": "v2\n"})
    chk.eq(run.result["totals"]["k_calls"], 3, "totals.k_calls")
    shas = []
    for step in (step1, step2):
        shas.extend(r.get("sha256") for r in step["receipts"])
    chk.eq(run.result["totals"]["receipt_count"], len(set(shas)),
           "totals.receipt_count dedup")


def check_C54(chk: Check, ctx: Any) -> None:
    runs = _runs(ctx, "C54")
    if len(runs) != 2:
        chk.fail("expected JS+Python C54 scenarios, got %d" % len(runs))
        return
    for run in runs:
        _check_persistence(chk, run)
    js = next((r for r in runs if r.language == "javascript"), None)
    py = next((r for r in runs if r.language == "python"), None)
    if js and py:
        a = normalize.parity_view(js.result)
        b = normalize.parity_view(py.result)
        if a != b:
            chk.fail("JS/Python C54 parity mismatch at %s"
                     % _first_diff(a, b, "$"))


def check_C55(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C55")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step = _step_status(chk, run, 0, "ok")
    chk.eq([r.get("verb") for r in step["responses"]], ["exec", "exec"],
           "response verbs")
    receipts = step.get("receipts") or []
    chk.eq(len(receipts), 2, "receipt count")
    if len(receipts) == 2:
        chk.eq(receipts[0].get("argv"), ["sh", "-c", "printf one"],
               "receipt 0 argv")
        chk.eq(receipts[1].get("argv"), ["sh", "-c", "printf two"],
               "receipt 1 argv")
        chk.ne(receipts[0].get("sha256"), receipts[1].get("sha256"),
               "receipt sha distinct")
        for idx, receipt in enumerate(receipts):
            cwd = receipt.get("cwd", "")
            chk.require(isinstance(cwd, str) and cwd.endswith("/ws"),
                        "receipt %d cwd workspace-scoped, got %r" % (idx, cwd))
    chk.eq(run.result["totals"]["receipt_count"], 2, "totals.receipt_count")


def check_C56(chk: Check, ctx: Any) -> None:
    run = _scenario(chk, ctx, "C56")
    if run is None:
        return
    chk.eq(run.result.get("status"), "ok", "scenario status")
    step1 = _step(run, 0)
    chk.eq(step1.get("kind"), "extract", "step1 kind")
    chk.eq(step1.get("status"), "extracted", "step1 status")
    chk.eq(step1.get("method"), "fence_language", "step1 method")
    chk.eq(step1.get("code"), "console.log(1)", "step1 code")
    step2 = _step(run, 1)
    chk.eq(step2.get("kind"), "extract", "step2 kind")
    chk.eq(step2.get("status"), "none", "step2 status")
    chk.eq(step2.get("method"), "none", "step2 method")
    chk.eq(step2.get("code"), None, "step2 code")
    _snapshot(chk, run, {"keep.txt": "keep\n"})
    totals = run.result["totals"]
    chk.eq(totals.get("k_calls"), 0, "totals.k_calls")
    chk.eq(totals.get("receipt_count"), 0, "totals.receipt_count")
    chk.eq(totals.get("observation_token_estimate"), 0, "observation estimate")
    chk.eq(totals.get("output_bytes"), 0, "output_bytes")
    chk.eq(run.result["runtime"].get("kind"), "node", "runtime initialized")


def check_C57(chk: Check, ctx: Any) -> None:
    runs = _runs(ctx, "C57")
    if len(runs) != 2:
        chk.fail("expected JS+Python C57 scenarios, got %d" % len(runs))
        return
    for run in runs:
        chk.eq(run.result.get("status"), "ok", "scenario status")
        step = _step_status(chk, run, 0, "ok")
        chk.eq(len(step["responses"]), 1, "responses length")
        response = step["responses"][0]
        chk.eq(response.get("verb"), "exec", "response verb")
        chk.eq(response["payload"].get("timed_out"), True,
               "kernel exec timeout payload")
        chk.eq(response["payload"].get("returncode"), -1, "exec returncode")
        chk.eq(len(step["receipts"]), 1, "receipt count")
        if step["receipts"]:
            chk.eq(step["receipts"][0].get("timed_out"), True,
                   "receipt timed_out")
        total_ms = run.result["totals"].get("duration_ms")
        chk.require(isinstance(total_ms, int) and total_ms < 5000,
                    "scenario wall time < 5s, got %rms" % total_ms)


def check_C58(chk: Check, ctx: Any) -> None:
    report = ctx.probes.get("C58")
    if not report:
        chk.fail("C58 schema/validation probe did not run")
        return
    chk.eq(report.get("cases_inputs_valid"), report.get("cases_inputs_total"),
           "all cases/*.json validate against input.schema.json")
    chk.require(report.get("cases_inputs_total", 0) >= 39,
                "expected at least 39 scenario inputs")
    chk.eq(report.get("result_invalid"), 0,
           "all emitted results validate against result.schema.json")
    chk.eq(report.get("extract_invalid"), 0,
           "all extract outputs validate against extract.schema.json")
    chk.eq(report.get("schema_parse_failures"), [], "all four schemas parse")
    chk.eq(report.get("llm_or_network_config_present"), False,
           "no LLM/network configuration in inputs/results")
    chk.eq(report.get("stdout_is_pure_result_json"), True,
           "host stdout carries only the result JSON")
    chk.eq(report.get("runner_runtime_source_audit"), True,
           "runner static security audit")
    chk.eq(report.get("host_source_audit"), True,
           "host static security audit")


CHECKS = {
    "C01": check_C01, "C02": check_C02, "C03": check_C03, "C04": check_C04,
    "C05": check_C05, "C06": check_C06, "C07": check_C07, "C08": check_C08,
    "C09": check_C09, "C10": check_C10, "C11": check_C11, "C12": check_C12,
    "C13": check_C13, "C14": check_C14, "C15": check_C15, "C16": check_C16,
    "C17": check_C17, "C18": check_C18, "C19": check_C19, "C20": check_C20,
    "C21": check_C21, "C22": check_C22, "C23": check_C23, "C24": check_C24,
    "C25": check_C25, "C26": check_C26, "C27": check_C27, "C28": check_C28,
    "C29": check_C29, "C30": check_C30, "C31": check_C31, "C32": check_C32,
    "C33": check_C33, "C34": check_C34, "C35": check_C35, "C36": check_C36,
    "C37": check_C37, "C38": check_C38, "C39": check_C39, "C40": check_C40,
    "C41": check_C41, "C42": check_C42, "C43": check_C43, "C44": check_C44,
    "C45": check_C45, "C46": check_C46, "C47": check_C47, "C48": check_C48,
    "C49": check_C49, "C50": check_C50, "C51": check_C51, "C52": check_C52,
    "C53": check_C53, "C54": check_C54, "C55": check_C55, "C56": check_C56,
    "C57": check_C57, "C58": check_C58,
}

CASE_IDS = ["C%02d" % n for n in range(1, 59)]
