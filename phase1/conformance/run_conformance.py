#!/usr/bin/env python3
"""Phase 1 conformance runner for GKH adapter protocol v1.

Stdlib-only, Python 3.9+ compatible. Implements CASES.md §A-H by invoking the
real host binary (phase1/host-rs/target/debug/gkh-adapter-host), the real
production adapters, and the test fixture adapters under fixtures/. It also
runs the real cargo build/test commands and static audits.

This script never touches grounded-kernel (it only reads its git status for the
submodule-clean case) and never modifies the host-rs or adapters trees.
"""

import argparse
import ast
import copy
import datetime
import hashlib
import json
import math
import os
import platform
import re
import select
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PHASE1 = REPO_ROOT / "phase1"
CONF_DIR = PHASE1 / "conformance"
FIX_DIR = CONF_DIR / "fixtures"
HOST_DIR = PHASE1 / "host-rs"
HOST_BIN = HOST_DIR / "target" / "debug" / "gkh-adapter-host"
RUST_GUEST_DIR = PHASE1 / "adapters" / "rust_gitops"
RUST_GUEST_TARGET = RUST_GUEST_DIR / "target" / "wasm32-unknown-unknown" / "release" / "gkh_gitops.wasm"

PROTOCOL_VERSION = "gkh-adapter/1.0"
ESTIMATE_METHOD = "canonical compact JSON UTF-8 bytes // 4"
TIMESTAMP_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{6}\+00:00$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")

RECEIPT_KEYS = [
    "argv", "cwd", "returncode", "stdout", "stderr", "started_at",
    "duration_ms", "timed_out", "stdin", "sha256", "prev_sha256",
]

ERROR_CODES = {
    "UNKNOWN_VERB", "INVALID_ARGS", "PATH_NOT_FOUND", "PATH_OUTSIDE_WORKSPACE",
    "CAPABILITY_DENIED", "TIMEOUT", "LIMIT_EXCEEDED", "ADAPTER_ERROR",
    "PROTOCOL_ERROR", "UNAVAILABLE", "CANCELLED",
}

DEFAULT_LIMITS = {
    "init_timeout_ms": 2000,
    "invoke_timeout_ms": 10000,
    "exec_timeout_ms": 5000,
    "max_output_bytes": 1048576,
    "wasm_fuel": 50000000,
    "wasm_memory_bytes": 16777216,
}

PERMISSIONS = {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}

GIT_ENV_FIXED = {
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
    "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
    "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
}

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

EXPECTED_VERB = {
    "summary": "git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace",
    "keywords": ["git", "status", "repository", "working tree", "branch", "dirty", "changes"],
    "input_schema": {
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "minLength": 1,
                "default": ".",
                "description": "Directory inside the workspace to run git status in.",
            }
        },
        "required": [],
        "additionalProperties": False,
    },
    "output_schema": {
        "type": "object",
        "properties": {
            "available": {"type": "boolean"},
            "path": {"type": "string"},
            "status": {"type": "string"},
            "error": {"type": "string"},
        },
        "required": ["available", "path", "status"],
        "additionalProperties": False,
    },
    "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
}

TRUNCATION_NOTE = (
    "payload exceeded budget={budget} tokens (canonical compact JSON UTF-8 bytes // 4 — "
    "heuristic chars-to-tokens estimate); list items and/or string content were dropped. "
    "Re-call with a larger budget or a narrower query for the rest."
)


def canonical_json_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def estimate(value):
    return len(canonical_json_bytes(value)) // 4


def short(value, limit=600):
    if isinstance(value, str):
        text = value
    else:
        try:
            text = json.dumps(value, sort_keys=True, ensure_ascii=True)
        except Exception:  # noqa: BLE001
            text = repr(value)
    if len(text) > limit:
        return text[:limit] + "...<%d chars>" % len(text)
    return text


def first_diff(a, b, path="$"):
    if type(a) is not type(b):
        return "%s: type %s != type %s (%s vs %s)" % (path, type(a).__name__, type(b).__name__, short(a, 160), short(b, 160))
    if isinstance(a, dict):
        ak = sorted(a.keys())
        bk = sorted(b.keys())
        if ak != bk:
            return "%s: keys %s != %s" % (path, ak, bk)
        for k in ak:
            d = first_diff(a[k], b[k], "%s.%s" % (path, k))
            if d:
                return d
        return None
    if isinstance(a, list):
        if len(a) != len(b):
            return "%s: len %d != %d" % (path, len(a), len(b))
        for i, (x, y) in enumerate(zip(a, b)):
            d = first_diff(x, y, "%s[%d]" % (path, i))
            if d:
                return d
        return None
    if a != b:
        return "%s: %s != %s" % (path, short(a, 220), short(b, 220))
    return None


class Case:
    def __init__(self, case_id, section, description):
        self.case_id = case_id
        self.section = section
        self.description = description
        self.assertions = 0
        self.failures = []
        self.details = {}
        self.status = "passed"

    def check(self, cond, msg):
        self.assertions += 1
        if not cond:
            self.failures.append(msg)
            return False
        return True

    def eq(self, actual, expected, label):
        self.assertions += 1
        if actual != expected:
            diff = first_diff(actual, expected)
            self.failures.append("%s: %s" % (label, diff or ("%s != %s" % (short(actual), short(expected)))))
            return False
        return True

    def ne(self, actual, unexpected, label):
        self.assertions += 1
        if actual == unexpected:
            self.failures.append("%s: unexpectedly equal to %s" % (label, short(unexpected)))
            return False
        return True

    def skip(self, reason):
        self.status = "skipped"
        self.details["skip_reason"] = reason

    def adapter_note(self, adapter_id, info):
        self.details.setdefault("adapters", {})[adapter_id] = info

    def finalize(self):
        if self.status != "skipped":
            self.status = "failed" if self.failures else "passed"
        return {
            "id": self.case_id,
            "section": self.section,
            "description": self.description,
            "status": self.status,
            "assertions": self.assertions,
            "failures": self.failures,
            "details": self.details,
        }


# ---------------------------------------------------------------------------
# Comment stripping for static audits (comments only; strings preserved)
# ---------------------------------------------------------------------------

def strip_python_comments(src):
    out = []
    i = 0
    n = len(src)
    state = None
    while i < n:
        c = src[i]
        if state is None:
            if c == "#":
                while i < n and src[i] != "\n":
                    i += 1
            elif src.startswith("'''", i) or src.startswith('"""', i):
                state = src[i:i + 3]
                out.append(state)
                i += 3
            elif c in "'\"":
                state = c
                out.append(c)
                i += 1
            else:
                out.append(c)
                i += 1
        else:
            if state in ("'", '"'):
                if c == "\\":
                    out.append(src[i:i + 2])
                    i += 2
                    continue
                out.append(c)
                i += 1
                if c == state:
                    state = None
            else:
                if src.startswith(state, i):
                    out.append(state)
                    i += 3
                    state = None
                elif c == "\\":
                    out.append(src[i:i + 2])
                    i += 2
                else:
                    out.append(c)
                    i += 1
    return "".join(out)


def strip_js_comments(src):
    out = []
    i = 0
    n = len(src)
    state = None
    while i < n:
        c = src[i]
        if state is None:
            if c == "/" and i + 1 < n and src[i + 1] == "/":
                i += 2
                while i < n and src[i] != "\n":
                    i += 1
            elif c == "/" and i + 1 < n and src[i + 1] == "*":
                i += 2
                while i + 1 < n and not (src[i] == "*" and src[i + 1] == "/"):
                    i += 1
                i += 2
            elif c in "'\"`":
                state = c
                out.append(c)
                i += 1
            else:
                out.append(c)
                i += 1
        else:
            if c == "\\":
                out.append(src[i:i + 2])
                i += 2
            else:
                out.append(c)
                i += 1
                if c == state:
                    state = None
    return "".join(out)


def strip_rust_comments(src):
    out = []
    i = 0
    n = len(src)
    block_depth = 0
    while i < n:
        if block_depth > 0:
            if src.startswith("/*", i):
                block_depth += 1
                i += 2
            elif src.startswith("*/", i):
                block_depth -= 1
                i += 2
            else:
                if src[i] == "\n":
                    out.append("\n")
                i += 1
            continue
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            i += 2
            while i < n and src[i] != "\n":
                i += 1
        elif c == "/" and i + 1 < n and src[i + 1] == "*":
            block_depth = 1
            i += 2
        elif c == "r" and (i + 1 < n and (src[i + 1] == '"' or src[i + 1] == "#")):
            j = i + 1
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                start = i
                j += 1
                end_marker = '"' + ("#" * hashes)
                pos = src.find(end_marker, j)
                if pos == -1:
                    out.append(src[start:])
                    i = n
                else:
                    i = pos + len(end_marker)
                    out.append(src[start:i])
            else:
                out.append(c)
                i += 1
        elif c == '"':
            start = i
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            out.append(src[start:i])
        elif c == "'":
            # char literal only if it closes within a few chars
            m = re.match(r"'(?:\\.|[^'\\])'", src[i:])
            if m:
                out.append(m.group(0))
                i += len(m.group(0))
            else:
                out.append(c)
                i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)



def strip_js_strings(src):
    """Replace string/template literal contents with spaces (keep newlines)."""
    out = []
    i = 0
    n = len(src)
    quote = None
    while i < n:
        c = src[i]
        if quote is None:
            if c in "'\"`":
                quote = c
                out.append(c)
                i += 1
            else:
                out.append(c)
                i += 1
        else:
            if c == "\\":
                out.append(" ")
                if i + 1 < n:
                    out.append("\n" if src[i + 1] == "\n" else " ")
                i += 2
            elif c == quote:
                quote = None
                out.append(c)
                i += 1
            elif c == "\n":
                out.append("\n")
                i += 1
            else:
                out.append(" ")
                i += 1
    return "".join(out)


# ---------------------------------------------------------------------------
# WASM binary parser (stdlib)
# ---------------------------------------------------------------------------

def _uleb(b, i):
    result = 0
    shift = 0
    while True:
        if i >= len(b):
            raise ValueError("truncated LEB128")
        x = b[i]
        i += 1
        result |= (x & 0x7F) << shift
        if (x & 0x80) == 0:
            return result, i
        shift += 7
        if shift > 63:
            raise ValueError("LEB128 too long")


def _read_name(b, i):
    length, i = _uleb(b, i)
    if i + length > len(b):
        raise ValueError("truncated name")
    name = b[i:i + length].decode("utf-8", errors="strict")
    return name, i + length


def _skip_limits(b, i):
    flags, i = _uleb(b, i)
    minimum, i = _uleb(b, i)
    maximum = None
    if flags & 1:
        maximum, i = _uleb(b, i)
    return minimum, maximum, i


def parse_wasm_module(path):
    data = Path(path).read_bytes()
    if len(data) < 8 or data[:4] != b"\x00asm":
        raise ValueError("not a wasm binary")
    version = int.from_bytes(data[4:8], "little")
    if version != 1:
        raise ValueError("unsupported wasm version %d" % version)
    imports = []
    exports = {}
    memory_min_pages = None
    i = 8
    while i < len(data):
        sid = data[i]
        i += 1
        size, i = _uleb(data, i)
        end = i + size
        if end > len(data):
            raise ValueError("section %d truncated" % sid)
        if sid == 2:
            count, i = _uleb(data, i)
            for _ in range(count):
                mod, i = _read_name(data, i)
                name, i = _read_name(data, i)
                kind = data[i]
                i += 1
                if kind == 0:
                    _, i = _uleb(data, i)
                    kname = "func"
                elif kind == 1:
                    i += 1
                    _, _, i = _skip_limits(data, i)
                    kname = "table"
                elif kind == 2:
                    minimum, _, i = _skip_limits(data, i)
                    kname = "memory"
                    if memory_min_pages is None:
                        memory_min_pages = minimum
                elif kind == 3:
                    i += 2
                    kname = "global"
                else:
                    raise ValueError("unsupported import kind %d" % kind)
                imports.append({"module": mod, "name": name, "kind": kname})
        elif sid == 5:
            count, i = _uleb(data, i)
            for _ in range(count):
                minimum, _, i = _skip_limits(data, i)
                if memory_min_pages is None:
                    memory_min_pages = minimum
        elif sid == 7:
            count, i = _uleb(data, i)
            kinds = {0: "func", 1: "table", 2: "memory", 3: "global"}
            for _ in range(count):
                name, i = _read_name(data, i)
                kind = data[i]
                i += 1
                _, i = _uleb(data, i)
                exports[name] = kinds.get(kind, "kind%d" % kind)
        i = end
    return {
        "imports": imports,
        "exports": exports,
        "memory_min_pages": memory_min_pages,
    }


# ---------------------------------------------------------------------------
# Sidecar manifest probe / simple interactive JSON-RPC probe
# ---------------------------------------------------------------------------

class JsonRpcProbe:
    def __init__(self, argv, cwd, env=None):
        self.proc = subprocess.Popen(
            argv,
            cwd=str(cwd),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        self.buf = b""
        self.next_id = 1
        self.stdout_fd = self.proc.stdout.fileno()

    def send(self, obj):
        data = json.dumps(obj, separators=(",", ":"), ensure_ascii=True).encode("utf-8") + b"\n"
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def read_message(self, timeout=10.0):
        deadline = time.monotonic() + timeout
        while True:
            if b"\n" in self.buf:
                line, self.buf = self.buf.split(b"\n", 1)
                if not line.strip():
                    continue
                return json.loads(line.decode("utf-8"))
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out waiting for adapter message")
            r, _, _ = select.select([self.stdout_fd], [], [], remaining)
            if not r:
                raise TimeoutError("timed out waiting for adapter message")
            chunk = os.read(self.stdout_fd, 65536)
            if chunk == b"":
                raise EOFError("adapter stdout closed")
            self.buf += chunk

    def request(self, method, params=None, timeout=10.0):
        req_id = self.next_id
        self.next_id += 1
        msg = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            msg["params"] = params
        self.send(msg)
        deadline = time.monotonic() + timeout
        while True:
            resp = self.read_message(max(0.01, deadline - time.monotonic()))
            if isinstance(resp, dict) and resp.get("id") == req_id:
                return resp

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


def resolve_sidecar_command(descriptor, descriptor_path):
    desc_dir = descriptor_path.parent
    argv = []
    for elem in descriptor.get("command", []):
        if "/" in elem and not os.path.isabs(elem):
            argv.append(str((desc_dir / elem).resolve()))
        else:
            argv.append(elem)
    return argv


def host_result_stdout(rc, stdout, stderr, elapsed):
    return {"rc": rc, "stdout": stdout, "stderr": stderr, "elapsed": elapsed}


# ---------------------------------------------------------------------------
# Main Runner
# ---------------------------------------------------------------------------

class Runner:
    def __init__(self, report_path, txt_path):
        self.report_path = Path(report_path)
        self.txt_path = Path(txt_path)
        self.tmp_root = Path(tempfile.mkdtemp(prefix="g")).resolve()
        self.ws = {}
        self.expected = {}
        self.cases = []
        self.host_build = None
        self.guest_build = None
        self.fixture_builds = {}
        self.host_tests = None
        self.submodule_before = ""
        self.submodule_after = None
        self.audit_python = None
        self.audit_node = None

    # ----- process helpers -----

    def base_env(self, extra=None):
        env = os.environ.copy()
        env["GIT_CEILING_DIRECTORIES"] = str(self.tmp_root)
        env["LC_ALL"] = "C"
        env["GIT_TERMINAL_PROMPT"] = "0"
        if extra:
            for k, v in extra.items():
                if v is None:
                    env.pop(k, None)
                else:
                    env[k] = str(v)
        return env

    def run_cmd(self, argv, cwd=REPO_ROOT, env=None, timeout=60):
        start = time.monotonic()
        try:
            proc = subprocess.run(
                [str(a) for a in argv],
                cwd=str(cwd),
                env=env if env is not None else self.base_env(),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            elapsed = time.monotonic() - start
            return proc.returncode, proc.stdout, proc.stderr, elapsed
        except subprocess.TimeoutExpired as exc:
            elapsed = time.monotonic() - start
            out = exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
            err = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
            return None, out, err + "\n[runner] subprocess timeout after %.3fs" % elapsed, elapsed

    # ----- fixture setup -----

    def git_env(self):
        env = os.environ.copy()
        env.update(GIT_ENV_FIXED)
        env["GIT_CEILING_DIRECTORIES"] = str(self.tmp_root)
        env["LC_ALL"] = "C"
        env["GIT_TERMINAL_PROMPT"] = "0"
        env["GIT_OPTIONAL_LOCKS"] = "0"
        env["GIT_CONFIG_NOSYSTEM"] = "1"
        return env

    def run_git(self, args, cwd, check=True):
        proc = subprocess.run(
            ["git"] + args,
            cwd=str(cwd),
            env=self.git_env(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        if check and proc.returncode != 0:
            raise RuntimeError("git %s failed in %s: %s" % (args, cwd, proc.stderr))
        return proc

    def make_clean_repo(self, path):
        path.mkdir(parents=True, exist_ok=True)
        self.run_git(["init", "-q", "-b", "main"], path)
        (path / "a.txt").write_text("one\n", encoding="utf-8")
        self.run_git(["add", "a.txt"], path)
        self.run_git(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"], path)

    def copy_repo(self, src, dst):
        shutil.copytree(str(src), str(dst), symlinks=True)

    def direct_git_status(self, path):
        proc = self.run_git(["status", "--porcelain", "-b"], path)
        return proc.stdout

    def setup_fixtures(self):
        self.ws = {}
        # The tiny-budget floor case requires a canonical workspace path that
        # exceeds the 80-code-point string-shrink threshold on every host.
        # macOS temp roots already do; short Linux/CI roots need an explicit
        # long component so the fixture is platform-independent.
        ws_clean = self.tmp_root / "ws_clean_workspace_deliberately_long_path_for_truncation_floor"
        self.make_clean_repo(ws_clean)
        self.ws["ws_clean"] = ws_clean

        for name, extra_kind in [
            ("ws_dirty", "dirty"),
            ("ws_many", "many"),
            ("ws_subdir", "subdir"),
            ("ws_symlink", "symlink"),
            ("ws_stdin", "plain"),
            ("ws_fixture", "fixture"),
        ]:
            dst = self.tmp_root / name
            self.copy_repo(ws_clean, dst)
            self.ws[name] = dst
            if extra_kind == "dirty":
                (dst / "a.txt").write_text("two\n", encoding="utf-8")
                (dst / "new.txt").write_text("new\n", encoding="utf-8")
            elif extra_kind == "many":
                for i in range(200):
                    (dst / ("f-%03d.txt" % i)).write_text("x\n", encoding="utf-8")
            elif extra_kind == "subdir":
                sub = dst / "sub"
                sub.mkdir()
                (sub / "inner.txt").write_text("inner\n", encoding="utf-8")
            elif extra_kind == "symlink":
                # outside is created below; symlink target is absolute
                pass
            elif extra_kind == "fixture":
                for d in ("abs", "sh", "root", "rel", "callback", "response"):
                    (dst / d).mkdir()

        outside = self.tmp_root / "outside"
        outside.mkdir()
        (outside / "secret.txt").write_text("secret\n", encoding="utf-8")
        self.outside = outside

        os.symlink(str(outside), str(self.ws["ws_symlink"] / "escape"))

        ws_nongit = self.tmp_root / "ws_nongit"
        (ws_nongit / "notrepo").mkdir(parents=True)
        (ws_nongit / "notrepo" / "file.txt").write_text("x\n", encoding="utf-8")
        self.ws["ws_nongit"] = ws_nongit

        self.expected["full_many_status"] = self.direct_git_status(self.ws["ws_many"])
        self.expected["subdir_status"] = self.direct_git_status(self.ws["ws_subdir"] / "sub")

        # node-only bin dir for the missing-git-binary case
        path_node = self.tmp_root / "path_node"
        path_node.mkdir()
        node_path = shutil.which("node")
        if node_path:
            os.symlink(node_path, str(path_node / "node"))
        self.path_node = path_node

        self.policy_cache = {}

    # ----- policy helpers -----

    def policy_obj(self, ws, variant="default"):
        limits = dict(DEFAULT_LIMITS)
        permissions = copy.deepcopy(PERMISSIONS)
        allowed = ["git_status"]
        if variant == "default":
            pass
        elif variant == "no_git":
            permissions["exec"] = []
        elif variant == "verb_denied":
            allowed = ["git_diff"]
        elif variant == "timeout_short":
            limits["invoke_timeout_ms"] = 250
            limits["exec_timeout_ms"] = 250
        elif variant == "exec_timeout":
            limits["exec_timeout_ms"] = 150
        elif variant == "tiny_fuel":
            limits["wasm_fuel"] = 1000
        elif variant == "small_output":
            limits["max_output_bytes"] = 16
        elif variant == "sleep_allowed":
            permissions["exec"] = ["sleep"]
            limits["exec_timeout_ms"] = 150
        elif variant == "cat_allowed":
            permissions["exec"] = ["cat"]
        elif variant == "missing_exec_allowed":
            permissions["exec"] = ["definitely-missing-exec"]
        elif variant == "wasm_timeout":
            limits["invoke_timeout_ms"] = 200
            limits["wasm_fuel"] = 10000000000
        else:
            raise ValueError("unknown policy variant %s" % variant)
        return {
            "protocol_version": PROTOCOL_VERSION,
            "workspace": str(ws),
            "permissions": permissions,
            "limits": limits,
            "allowed_verbs": allowed,
        }

    def write_policy(self, name, obj):
        pdir = self.tmp_root / "policies"
        pdir.mkdir(exist_ok=True)
        path = pdir / (name + ".json")
        path.write_text(json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
        return path

    def ensure_policy(self, ws, variant="default"):
        key = (str(ws), variant)
        if key not in self.policy_cache:
            path = self.write_policy("%s-%s" % (Path(ws).name, variant), self.policy_obj(ws, variant))
            self.policy_cache[key] = path
        return self.policy_cache[key]

    def fixture_descriptor(self, name):
        return FIX_DIR / name / "descriptor.json"

    # ----- normalization / envelope validation -----

    def normalize_string(self, s, ws):
        repls = [
            (str(ws), "<WS>"),
            (str(self.tmp_root), "<TMP>"),
            (str(REPO_ROOT), "<REPO>"),
        ]
        repls.sort(key=lambda kv: -len(kv[0]))
        for old, new in repls:
            if old:
                s = s.replace(old, new)
        return s

    def normalize_value_paths(self, value, ws):
        if isinstance(value, str):
            return self.normalize_string(value, ws)
        if isinstance(value, dict):
            return {k: self.normalize_value_paths(v, ws) for k, v in value.items()}
        if isinstance(value, list):
            return [self.normalize_value_paths(v, ws) for v in value]
        return value

    def validate_envelope(self, case, env, ws, expected_budget, label=""):
        info = {"receipt_count": 0, "seals_valid": True, "chain_valid": True}
        if not case.check(isinstance(env, dict), "%s envelope is not an object" % label):
            return info
        required = {
            "protocol_version", "adapter_id", "verb", "ok", "budget",
            "token_estimate", "estimate_method", "truncated", "provenance",
        }
        optional = {"payload", "error", "truncation_note"}
        keys = set(env.keys())
        case.check(required.issubset(keys), "%s missing top-level fields: %s" % (label, sorted(required - keys)))
        case.check(keys.issubset(required | optional), "%s extra top-level fields: %s" % (label, sorted(keys - required - optional)))
        case.eq(env.get("protocol_version"), PROTOCOL_VERSION, "%s protocol_version" % label)
        case.check(isinstance(env.get("adapter_id"), (str, type(None))), "%s adapter_id type" % label)
        case.check(isinstance(env.get("verb"), (str, type(None))), "%s verb type" % label)
        case.check(isinstance(env.get("ok"), bool), "%s ok must be bool" % label)
        case.check(isinstance(env.get("budget"), int) and not isinstance(env.get("budget"), bool), "%s budget int" % label)
        if isinstance(env.get("budget"), int) and not isinstance(env.get("budget"), bool):
            case.eq(env.get("budget"), expected_budget, "%s budget" % label)
        case.eq(env.get("estimate_method"), ESTIMATE_METHOD, "%s estimate_method" % label)
        case.check(isinstance(env.get("truncated"), bool), "%s truncated bool" % label)
        has_payload = "payload" in env
        has_error = "error" in env
        case.check(has_payload != has_error, "%s must have exactly one of payload/error" % label)
        if has_error:
            err = env.get("error")
            if case.check(isinstance(err, dict), "%s error object" % label):
                case.check({"code", "message"}.issubset(set(err.keys())), "%s error missing code/message" % label)
                case.check(set(err.keys()).issubset({"code", "message", "target", "details"}), "%s error extra keys %s" % (label, sorted(set(err.keys()) - {"code", "message", "target", "details"})))
                case.check(err.get("code") in ERROR_CODES, "%s error.code invalid: %r" % (label, err.get("code")))
                case.check(isinstance(err.get("message"), str) and len(err.get("message", "")) > 0, "%s error.message nonempty string" % label)
                if "target" in err:
                    case.check(isinstance(err["target"], str), "%s error.target string" % label)
                if "details" in err:
                    case.check(isinstance(err["details"], dict), "%s error.details object" % label)
            case.eq(env.get("ok"), False, "%s ok false for error envelope" % label)
            case.eq(env.get("token_estimate"), 0, "%s error token_estimate 0" % label)
            case.eq(env.get("truncated"), False, "%s error truncated false" % label)
            case.check("truncation_note" not in env, "%s error envelope has truncation_note" % label)
        if has_payload:
            payload = env.get("payload")
            if case.check(isinstance(payload, dict), "%s payload object" % label):
                case.eq(env.get("ok"), "error" not in payload, "%s ok mirrors payload.error absence" % label)
                case.eq(env.get("token_estimate"), estimate(payload), "%s token_estimate == estimate(raw payload)" % label)
        if env.get("truncated") is True:
            case.check(isinstance(env.get("truncation_note"), str) and len(env.get("truncation_note", "")) > 0, "%s truncation_note required when truncated" % label)
        else:
            case.check("truncation_note" not in env, "%s truncation_note forbidden when not truncated" % label)

        prov = env.get("provenance")
        if case.check(isinstance(prov, dict), "%s provenance object" % label):
            pkeys = set(prov.keys())
            preq = {"commands", "events", "timestamp", "workspace", "adapter"}
            case.check(pkeys == preq, "%s provenance keys exact (got %s)" % (label, sorted(pkeys)))
            ts = prov.get("timestamp")
            case.check(isinstance(ts, str) and bool(TIMESTAMP_RE.match(ts)), "%s provenance.timestamp format: %r" % (label, ts))
            case.eq(prov.get("workspace"), str(ws), "%s provenance.workspace raw" % label)
            events = prov.get("events")
            if case.check(isinstance(events, list), "%s provenance.events array" % label):
                for idx, ev in enumerate(events):
                    if case.check(isinstance(ev, dict), "%s events[%d] object" % (label, idx)):
                        case.check(set(ev.keys()) == {"type", "permission", "target", "verb", "message"}, "%s events[%d] keys exact" % (label, idx))
                        case.eq(ev.get("type"), "permission_denied", "%s events[%d].type" % (label, idx))
                        for k in ("permission", "target", "verb", "message"):
                            case.check(isinstance(ev.get(k), str), "%s events[%d].%s string" % (label, idx, k))
                        case.check(isinstance(ev.get("message"), str) and len(ev.get("message", "")) > 0, "%s events[%d].message nonempty" % (label, idx))
            adapter = prov.get("adapter")
            if case.check(isinstance(adapter, dict), "%s provenance.adapter object" % label):
                case.check(set(adapter.keys()) == {"id", "language", "transport", "kind"}, "%s provenance.adapter keys exact" % label)
                case.check(adapter.get("kind") in ("wasm", "sidecar"), "%s provenance.adapter.kind" % label)
                for k in ("id", "language", "transport"):
                    case.check(isinstance(adapter.get(k), str), "%s provenance.adapter.%s string" % (label, k))
            commands = prov.get("commands")
            if case.check(isinstance(commands, list), "%s provenance.commands array" % label):
                info["receipt_count"] = len(commands)
                prev_sha = ""
                for idx, rec in enumerate(commands):
                    meta = self.validate_receipt(case, rec, idx, prev_sha, "%s commands[%d]" % (label, idx))
                    if not meta["hash_valid"]:
                        info["seals_valid"] = False
                    if not meta["chain_valid"]:
                        info["chain_valid"] = False
                    if idx > 0 or True:
                        prev_sha = rec.get("sha256", "") if isinstance(rec, dict) else ""
        return info

    def validate_receipt(self, case, rec, idx, prev_sha, label):
        result = {"hash_valid": False, "chain_valid": False, "sha256": None}
        if not case.check(isinstance(rec, dict), "%s receipt object" % label):
            return result
        case.eq(sorted(rec.keys()), sorted(RECEIPT_KEYS), "%s receipt field set" % label)
        case.check(isinstance(rec.get("argv"), list) and len(rec.get("argv", [])) > 0 and all(isinstance(x, str) for x in rec.get("argv", [])), "%s argv nonempty string array" % label)
        case.check(isinstance(rec.get("cwd"), str) and len(rec.get("cwd", "")) > 0, "%s cwd nonempty string" % label)
        rc = rec.get("returncode")
        case.check(isinstance(rc, int) and not isinstance(rc, bool), "%s returncode integer" % label)
        case.check(isinstance(rec.get("stdout"), str), "%s stdout string" % label)
        case.check(isinstance(rec.get("stderr"), str), "%s stderr string" % label)
        started = rec.get("started_at")
        case.check(isinstance(started, str) and bool(TIMESTAMP_RE.match(started)), "%s started_at format: %r" % (label, started))
        dur = rec.get("duration_ms")
        case.check(isinstance(dur, int) and not isinstance(dur, bool) and dur >= 0, "%s duration_ms integer >=0" % label)
        case.check(isinstance(rec.get("timed_out"), bool), "%s timed_out bool" % label)
        case.check(isinstance(rec.get("stdin"), str), "%s stdin string" % label)
        sha = rec.get("sha256")
        sha_ok = isinstance(sha, str) and bool(SHA_RE.match(sha))
        case.check(sha_ok, "%s sha256 64 lowercase hex" % label)
        prev = rec.get("prev_sha256")
        prev_fmt_ok = isinstance(prev, str) and (prev == "" or bool(SHA_RE.match(prev)))
        case.check(prev_fmt_ok, "%s prev_sha256 format" % label)
        expected_prev = "" if idx == 0 else prev_sha
        chain_ok = isinstance(prev, str) and prev == expected_prev
        case.check(chain_ok, "%s prev_sha256 chain (expected %r, got %r)" % (label, expected_prev, prev))
        body = dict(rec)
        body["sha256"] = ""
        body["prev_sha256"] = prev
        try:
            recomputed = hashlib.sha256(canonical_json_bytes(body)).hexdigest()
        except Exception as exc:  # noqa: BLE001
            recomputed = "<error:%s>" % exc
        hash_ok = sha_ok and recomputed == sha
        case.check(hash_ok, "%s seal recomputation (stored %r, computed %r)" % (label, sha, recomputed))
        result["hash_valid"] = bool(hash_ok)
        result["chain_valid"] = bool(chain_ok)
        result["sha256"] = sha
        return result

    def normalize_envelope(self, env, ws):
        norm = copy.deepcopy(env)
        path_norm = self.normalize_value_paths(norm, ws)

        def walk(value, key=None):
            if isinstance(value, dict):
                out = {}
                for k, v in value.items():
                    if k in ("timestamp", "started_at"):
                        out[k] = "<TIMESTAMP>"
                    else:
                        out[k] = walk(v, k)
                return out
            if isinstance(value, list):
                return [walk(v, key) for v in value]
            return value

        norm = walk(path_norm)
        if isinstance(norm.get("error"), dict) and isinstance(norm["error"].get("message"), str):
            norm["error"]["message"] = "<MSG>"
        prov = norm.get("provenance")
        if isinstance(prov, dict):
            for ev in prov.get("events") or []:
                if isinstance(ev, dict) and isinstance(ev.get("message"), str):
                    ev["message"] = "<MSG>"
            for rec in prov.get("commands") or []:
                if isinstance(rec, dict):
                    if "duration_ms" in rec:
                        rec["duration_ms"] = "<DURATION>"
                    if "sha256" in rec:
                        rec["sha256"] = "<SHA256>"
                    if "prev_sha256" in rec:
                        rec["prev_sha256"] = "" if rec.get("prev_sha256") == "" else "<PREV>"
        return norm

    def strip_adapter_identity(self, norm):
        out = copy.deepcopy(norm)
        out.pop("adapter_id", None)
        prov = out.get("provenance")
        if isinstance(prov, dict):
            prov.pop("adapter", None)
        return out

    def expected_adapter_prov(self, adapter):
        return {
            "id": adapter["id"],
            "language": adapter["language"],
            "transport": adapter["transport"],
            "kind": adapter["kind"],
        }

    # ----- host CLI wrappers -----

    def parse_one_line_json(self, case, rc, stdout, stderr, label, check_canonical=True):
        if not case.eq(rc, 0, "%s exit code" % label):
            case.failures.append("%s stderr: %s" % (label, short(stderr, 400)))
            return None
        ok_line = case.check(
            isinstance(stdout, str) and stdout.endswith("\n") and stdout.count("\n") == 1,
            "%s stdout must be exactly one JSON line + newline (got %r)" % (label, short(stdout, 200)),
        )
        if not ok_line:
            return None
        try:
            parsed = json.loads(stdout)
        except Exception as exc:  # noqa: BLE001
            case.check(False, "%s stdout is not valid JSON: %s (%s)" % (label, exc, short(stdout, 200)))
            return None
        if check_canonical:
            canonical = canonical_json_bytes(parsed).decode("utf-8") + "\n"
            if not case.check(stdout == canonical, "%s stdout is not canonical JSON (expected %s, got %s)" % (label, short(canonical, 160), short(stdout, 160))):
                # host emitted non-canonical but parseable JSON; continue assertions
                pass
        return parsed

    def invoke_raw(self, descriptor, ws, args, policy_variant="default", policy_path=None,
                   verb="git_status", budget=None, env_extra=None, timeout=40, cwd=None):
        if policy_path is None:
            policy_path = self.ensure_policy(ws, policy_variant)
        if isinstance(args, str):
            args_text = args
        else:
            args_text = json.dumps(args, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
        argv = [
            str(HOST_BIN), "invoke",
            "--adapter", str(descriptor),
            "--policy", str(policy_path),
            "--verb", verb,
            "--args", args_text,
        ]
        if budget is not None:
            argv.extend(["--budget", str(budget)])
        return self.run_cmd(argv, cwd=cwd or REPO_ROOT, env=self.base_env(env_extra), timeout=timeout)

    def invoke(self, case, adapter_or_desc, ws, args, policy_variant="default", policy_path=None,
               verb="git_status", budget=None, env_extra=None, expected_exit=0, timeout=40,
               label=None, expect_payload=None, expect_error=None, adapter_meta=None, cwd=None):
        descriptor = adapter_or_desc["descriptor"] if isinstance(adapter_or_desc, dict) else adapter_or_desc
        label = label or ("invoke[%s]" % (adapter_or_desc["id"] if isinstance(adapter_or_desc, dict) else Path(descriptor).parent.name))
        expected_budget = budget if budget is not None else 400
        rc, stdout, stderr, elapsed = self.invoke_raw(
            descriptor, ws, args, policy_variant=policy_variant, policy_path=policy_path,
            verb=verb, budget=budget, env_extra=env_extra, timeout=timeout, cwd=cwd,
        )
        result = {"rc": rc, "stdout": stdout, "stderr": stderr, "elapsed": elapsed, "raw": None, "norm": None, "info": None}
        if expected_exit == 2:
            case.eq(rc, 2, "%s exit code" % label)
            case.eq(stdout, "", "%s stdout empty on exit 2" % label)
            case.check(len(stderr.strip()) > 0, "%s stderr non-empty on exit 2" % label)
            return result
        case.eq(rc, expected_exit, "%s exit code" % label)
        if rc != expected_exit:
            return result
        parsed = self.parse_one_line_json(case, rc, stdout, stderr, label, check_canonical=True)
        if parsed is None:
            return result
        result["raw"] = parsed
        info = self.validate_envelope(case, parsed, ws, expected_budget, label)
        result["info"] = info
        result["norm"] = self.normalize_envelope(parsed, ws)
        if expect_payload is not None:
            self.check_expected_payload(case, result["norm"], label, expect_payload)
        if expect_error is not None:
            self.check_expected_error(case, parsed, label, expect_error)
        if adapter_meta is not None:
            prov_adapter = parsed.get("provenance", {}).get("adapter")
            case.eq(prov_adapter, self.expected_adapter_prov(adapter_meta), "%s provenance.adapter" % label)
            case.eq(parsed.get("adapter_id"), adapter_meta["id"], "%s adapter_id" % label)
        return result

    def check_expected_payload(self, case, env, label, expected_payload):
        case.check("payload" in env and "error" not in env, "%s expected payload envelope, got %s" % (label, short(env.get("error"))))
        if "payload" in env:
            case.eq(env["payload"], expected_payload, "%s payload" % label)

    def check_expected_error(self, case, env, label, expected_error):
        case.check("error" in env and "payload" not in env, "%s expected error envelope, got payload %s" % (label, short(env.get("payload"))))
        if "error" in env:
            err = env["error"]
            if isinstance(expected_error, str):
                case.eq(err.get("code"), expected_error, "%s error.code" % label)
            elif isinstance(expected_error, dict):
                for k, v in expected_error.items():
                    if v is not None:
                        case.eq(err.get(k), v, "%s error.%s" % (label, k))
        if "payload" in env:
            # explicit CASES requirement: must not be a payload envelope
            case.check(False, "%s must not return payload: %s" % (label, short(env["payload"], 200)))

    def run_discover(self, case, descriptor, ws, task=None, policy_variant="default", policy_path=None, label="discover"):
        if policy_path is None:
            policy_path = self.ensure_policy(ws, policy_variant)
        argv = [str(HOST_BIN), "discover", "--adapter", str(descriptor), "--policy", str(policy_path)]
        if task is not None:
            argv.extend(["--task", task])
        rc, stdout, stderr, elapsed = self.run_cmd(argv, cwd=REPO_ROOT, env=self.base_env(), timeout=40)
        parsed = self.parse_one_line_json(case, rc, stdout, stderr, label, check_canonical=True)
        if parsed is None:
            return None
        if case.check(isinstance(parsed, dict), "%s catalog object" % label):
            keys = set(parsed.keys())
            req = {"protocol_version", "adapter_id", "language", "transport", "verbs", "requested_permissions", "filtered", "token_estimate", "estimate_method"}
            case.check(keys == req, "%s catalog keys exact (got %s)" % (label, sorted(keys)))
            case.eq(parsed.get("protocol_version"), PROTOCOL_VERSION, "%s protocol_version" % label)
            case.eq(parsed.get("estimate_method"), ESTIMATE_METHOD, "%s estimate_method" % label)
            case.check(isinstance(parsed.get("adapter_id"), str), "%s adapter_id string" % label)
            case.check(parsed.get("language") in ("python", "javascript", "rust"), "%s language" % label)
            case.check(parsed.get("transport") in ("stdio-jsonrpc", "wasm-core"), "%s transport" % label)
            case.check(isinstance(parsed.get("filtered"), bool), "%s filtered bool" % label)
            case.check(isinstance(parsed.get("token_estimate"), int) and not isinstance(parsed.get("token_estimate"), bool) and parsed.get("token_estimate") >= 0, "%s token_estimate int>=0" % label)
            case.check(isinstance(parsed.get("requested_permissions"), dict), "%s requested_permissions object" % label)
            verbs = parsed.get("verbs")
            if case.check(isinstance(verbs, list), "%s verbs array" % label):
                for i, v in enumerate(verbs):
                    if case.check(isinstance(v, dict), "%s verbs[%d] object" % (label, i)):
                        case.check(set(v.keys()) == {"name", "summary", "keywords", "required_permissions", "input_schema"}, "%s verbs[%d] keys exact" % (label, i))
                        case.check(isinstance(v.get("name"), str), "%s verbs[%d].name string" % (label, i))
                        case.check(isinstance(v.get("summary"), str), "%s verbs[%d].summary string" % (label, i))
                        case.check(isinstance(v.get("keywords"), list) and all(isinstance(k, str) for k in v.get("keywords", [])), "%s verbs[%d].keywords" % (label, i))
                        case.check(isinstance(v.get("required_permissions"), dict), "%s verbs[%d].required_permissions object" % (label, i))
                        case.check(isinstance(v.get("input_schema"), dict), "%s verbs[%d].input_schema object" % (label, i))
            without_est = copy.deepcopy(parsed)
            without_est.pop("token_estimate", None)
            case.eq(parsed.get("token_estimate"), estimate(without_est), "%s token_estimate recomputed" % label)
        return parsed

    # ----- adapter manifest probing (actual adapter processes / guest) -----

    def probe_sidecar_manifest(self, adapter):
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        argv = resolve_sidecar_command(descriptor, descriptor_path)
        probe = JsonRpcProbe(argv, descriptor_path.parent, env=self.base_env())
        try:
            resp = probe.request("manifest", {}, timeout=15.0)
            if "error" in resp:
                raise RuntimeError("manifest error: %s" % short(resp))
            result = resp.get("result")
            if not isinstance(result, dict):
                raise RuntimeError("manifest result not object")
            return result
        finally:
            probe.close()

    def probe_wasm_manifest(self, adapter):
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        module_path = Path(descriptor["module"])
        if not module_path.is_absolute():
            module_path = (descriptor_path.parent / module_path).resolve()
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
const text = new TextDecoder('utf-8').decode(mem.slice(ptr, ptr + len));
process.stdout.write(text);
"""
        env = os.environ.copy()
        env["GKH_MODULE_PATH"] = str(module_path)
        rc, stdout, stderr, elapsed = self.run_cmd(["node", "-e", script], cwd=REPO_ROOT, env=env, timeout=20)
        if rc != 0:
            raise RuntimeError("node wasm manifest probe failed rc=%s stderr=%s" % (rc, short(stderr)))
        result = json.loads(stdout)
        return result

    def probe_manifest(self, adapter):
        if adapter["kind"] == "sidecar":
            return self.probe_sidecar_manifest(adapter)
        return self.probe_wasm_manifest(adapter)

    def probe_wasm_init(self, adapter, init_params):
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        module_path = Path(descriptor["module"])
        if not module_path.is_absolute():
            module_path = (descriptor_path.parent / module_path).resolve()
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
const enc = new TextEncoder();
const data = enc.encode(process.env.GKH_INIT_PARAMS);
const ptr = exp.alloc(data.length);
if (!ptr) throw new Error('guest alloc failed');
new Uint8Array(exp.memory.buffer).set(data, ptr);
const packed = exp.gkh_init(ptr, data.length);
const len = Number(packed & 0xffffffffn);
const rptr = Number((packed >> 32n) & 0xffffffffn);
const out = new TextDecoder('utf-8').decode(new Uint8Array(exp.memory.buffer).slice(rptr, rptr + len));
try { exp.dealloc(ptr, data.length); exp.dealloc(rptr, len); } catch (_e) {}
process.stdout.write(out);
"""
        env = os.environ.copy()
        env["GKH_MODULE_PATH"] = str(module_path)
        env["GKH_INIT_PARAMS"] = json.dumps(init_params, separators=(",", ":"), ensure_ascii=True)
        rc, stdout, stderr, elapsed = self.run_cmd(["node", "-e", script], cwd=REPO_ROOT, env=env, timeout=20)
        if rc != 0:
            raise RuntimeError("node wasm init probe failed rc=%s stderr=%s" % (rc, short(stderr)))
        return json.loads(stdout)

    # ----- fixture / self contained probes -----

    def probe_sidecar_lifecycle(self, case, adapter):
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        argv = resolve_sidecar_command(descriptor, descriptor_path)
        ws = self.ws["ws_clean"]
        policy = self.policy_obj(ws, "default")
        label = "lifecycle[%s]" % adapter["id"]
        probe = JsonRpcProbe(argv, descriptor_path.parent, env=self.base_env())
        try:
            # invoke before initialize
            resp = probe.request("invoke", {
                "protocol_version": PROTOCOL_VERSION,
                "verb": "git_status",
                "args": {"path": str(ws)},
                "budget": 400,
            }, timeout=10.0)
            if case.check("error" in resp, "%s invoke-before-init must return JSON-RPC error, got %s" % (label, short(resp))):
                err = resp["error"]
                case.eq((err.get("data") or {}).get("code"), "PROTOCOL_ERROR", "%s invoke-before-init error data.code" % label)
            # manifest
            resp = probe.request("manifest", {}, timeout=10.0)
            manifest = resp.get("result")
            if case.check(isinstance(manifest, dict), "%s manifest result object" % label):
                case.eq((manifest.get("adapter") or {}).get("id"), adapter["id"], "%s manifest adapter.id" % label)
            # unknown method
            resp = probe.request("definitely/unknown", {}, timeout=10.0)
            if case.check("error" in resp, "%s unknown method returns error" % label):
                err = resp["error"]
                case.eq(err.get("code"), -32601, "%s unknown method JSON-RPC code" % label)
                case.eq((err.get("data") or {}).get("code"), "UNKNOWN_METHOD", "%s unknown method data.code" % label)
            # initialize
            init_params = {
                "protocol_version": PROTOCOL_VERSION,
                "workspace": str(ws),
                "permissions": policy["permissions"],
                "limits": policy["limits"],
            }
            resp = probe.request("initialize", init_params, timeout=10.0)
            result = resp.get("result")
            if case.check(isinstance(result, dict), "%s initialize result object" % label):
                case.eq(result.get("ok"), True, "%s initialize ok" % label)
                case.eq(result.get("protocol_version"), PROTOCOL_VERSION, "%s initialize protocol_version" % label)
                case.eq(result.get("adapter_id"), adapter["id"], "%s initialize adapter_id" % label)
            # health
            resp = probe.request("health", {}, timeout=10.0)
            result = resp.get("result")
            if case.check(isinstance(result, dict), "%s health result object" % label):
                case.eq(result.get("ok"), True, "%s health ok" % label)
                case.eq(result.get("adapter_id"), adapter["id"], "%s health adapter_id" % label)
            # shutdown + exit within 200ms exit 0
            resp = probe.request("shutdown", {}, timeout=10.0)
            result = resp.get("result")
            if case.check(isinstance(result, dict), "%s shutdown result object" % label):
                case.eq(result.get("ok"), True, "%s shutdown ok" % label)
            t0 = time.monotonic()
            try:
                exit_code = probe.proc.wait(timeout=0.2)
                elapsed_shutdown = time.monotonic() - t0
                case.eq(exit_code, 0, "%s shutdown process exit code" % label)
                case.check(elapsed_shutdown <= 0.2, "%s shutdown exit within 200ms (took %.3fs)" % (label, elapsed_shutdown))
            except subprocess.TimeoutExpired:
                case.check(False, "%s sidecar did not exit within 200ms after shutdown" % label)
        finally:
            probe.close()

    def require_host_tests(self, case, patterns, label, require=True):
        if self.host_tests is None:
            case.check(False, "%s: host cargo test was not run" % label)
            return []
        suite = self.host_tests
        if not suite["rc"] == 0:
            case.check(False, "%s: host cargo test failed (rc=%s)" % (label, suite["rc"]))
        matched = []
        for name, status in suite["tests"].items():
            if any(re.search(p, name, re.IGNORECASE) for p in patterns):
                matched.append((name, status))
        case.details.setdefault("host_unit_tests", {})[label] = {
            "patterns": patterns,
            "matched": [{"name": n, "status": s} for n, s in matched],
        }
        if require:
            case.check(len(matched) > 0, "%s: no host unit test matched patterns %s (available: %s)" % (label, patterns, short(sorted(suite["tests"].keys()), 500)))
        for name, status in matched:
            case.eq(status, "ok", "%s: host test %s status" % (label, name))
        return matched

    # ----- prereq builds & host tests -----

    def capture_submodule(self):
        proc = subprocess.run(
            ["git", "-C", str(REPO_ROOT / "grounded-kernel"), "status", "--porcelain"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
        )
        if proc.returncode != 0:
            return "ERROR:%s" % proc.stderr.strip()
        return proc.stdout

    def build_all(self):
        self.submodule_before = self.capture_submodule()
        # host build
        if HOST_DIR.exists():
            rc, out, err, elapsed = self.run_cmd(["cargo", "build", "--offline"], cwd=HOST_DIR, env=os.environ.copy(), timeout=600)
            self.host_build = {"rc": rc, "stdout": out, "stderr": err, "elapsed": elapsed}
        else:
            self.host_build = {"rc": 127, "stdout": "", "stderr": "phase1/host-rs does not exist", "elapsed": 0.0}
        # rust guest build
        if RUST_GUEST_DIR.exists():
            rc, out, err, elapsed = self.run_cmd(
                ["cargo", "build", "--release", "--target", "wasm32-unknown-unknown", "--offline"],
                cwd=RUST_GUEST_DIR, env=os.environ.copy(), timeout=600,
            )
            self.guest_build = {"rc": rc, "stdout": out, "stderr": err, "elapsed": elapsed}
        else:
            self.guest_build = {"rc": 127, "stdout": "", "stderr": "phase1/adapters/rust_gitops does not exist", "elapsed": 0.0}
        # fixture wasm guests
        for name in ("forbidden_import", "infinite_loop", "memory_hog", "instance_counter"):
            crate = FIX_DIR / name / "guest_src"
            out_wasm = FIX_DIR / name / "guest.wasm"
            rc, out, err, elapsed = self.run_cmd(
                ["cargo", "build", "--release", "--target", "wasm32-unknown-unknown", "--offline"],
                cwd=crate, env=os.environ.copy(), timeout=300,
            )
            info = {"rc": rc, "stdout": out, "stderr": err, "elapsed": elapsed, "copied": False}
            if rc == 0:
                candidates = sorted((crate / "target" / "wasm32-unknown-unknown" / "release").glob("*.wasm"))
                if candidates:
                    shutil.copyfile(str(candidates[0]), str(out_wasm))
                    info["copied"] = True
                else:
                    info["stderr"] += "\nno .wasm output found"
            self.fixture_builds[name] = info
        # host cargo tests
        if HOST_DIR.exists() and self.host_build["rc"] == 0:
            rc, out, err, elapsed = self.run_cmd(["cargo", "test", "--offline"], cwd=HOST_DIR, env=os.environ.copy(), timeout=900)
            tests = {}
            for line in out.splitlines():
                m = re.match(r"^test\s+(.+?)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$", line.strip())
                if m:
                    tests[m.group(1)] = m.group(2)
            suite_results = []
            for line in (out + "\n" + err).splitlines():
                if "test result:" in line:
                    suite_results.append(line.strip())
            self.host_tests = {"rc": rc, "stdout": out, "stderr": err, "elapsed": elapsed, "tests": tests, "suite_results": suite_results}
        else:
            self.host_tests = {"rc": None, "stdout": "", "stderr": "host build failed; cargo test not run", "elapsed": 0.0, "tests": {}, "suite_results": []}

    # ------------------------------------------------------------------
    # Case implementations
    # ------------------------------------------------------------------

    def run_case(self, case_id, section, description, func):
        case = Case(case_id, section, description)
        try:
            func(case)
        except Exception as exc:  # noqa: BLE001
            case.check(False, "runner exception: %s: %s\n%s" % (type(exc).__name__, exc, traceback.format_exc()))
        self.cases.append(case.finalize())

    def build_cases(self):
        self.run_case("manifest-parity", "A", "Manifest parity + exact git_status verb across all 3 adapters", self.case_manifest_parity)
        self.run_case("discover-full", "A", "discover catalog schema/token estimate across all 3", self.case_discover_full)
        self.run_case("discover-task-match", "A", "discover --task match", self.case_discover_task_match)
        self.run_case("discover-task-keyword", "A", "discover --task keyword", self.case_discover_task_keyword)
        self.run_case("discover-task-nomatch", "A", "discover --task fallback", self.case_discover_task_nomatch)
        self.run_case("discover-bad-descriptor", "A", "discover invalid descriptor exit 2", self.case_discover_bad_descriptor)
        self.run_case("discover-bad-policy", "A", "discover invalid policy exit 2", self.case_discover_bad_policy)
        self.run_case("version", "A", "--version exact output", self.case_version)

        self.run_case("git-clean", "B", "clean repo status", self.case_git_clean)
        self.run_case("git-clean-explicit-path", "B", "clean repo explicit path '.'", self.case_git_clean_explicit)
        self.run_case("git-dirty", "B", "dirty repo status", self.case_git_dirty)
        self.run_case("git-subdir", "B", "git_status in subdirectory", self.case_git_subdir)
        self.run_case("git-nongit", "B", "non-git directory", self.case_git_nongit)
        self.run_case("git-unknown-verb", "B", "unknown verb", self.case_git_unknown_verb)
        self.run_case("git-invalid-args-type", "B", "args path wrong type", self.case_git_invalid_args_type)
        self.run_case("git-invalid-args-empty", "B", "args path empty", self.case_git_invalid_args_empty)
        self.run_case("git-invalid-args-extra", "B", "args extra key", self.case_git_invalid_args_extra)
        self.run_case("git-invalid-args-array", "B", "args array -> CLI exit 2", self.case_git_invalid_args_array)
        self.run_case("git-invalid-args-badjson", "B", "args bad JSON -> CLI exit 2", self.case_git_invalid_args_badjson)
        self.run_case("git-path-not-found", "B", "path not found", self.case_git_path_not_found)
        self.run_case("git-path-is-file", "B", "path is file", self.case_git_path_is_file)
        self.run_case("git-path-outside-rel", "B", "relative path outside workspace", self.case_git_path_outside_rel)
        self.run_case("git-path-outside-abs", "B", "absolute path outside workspace", self.case_git_path_outside_abs)
        self.run_case("git-path-symlink-escape", "B", "symlink escape", self.case_git_path_symlink_escape)
        self.run_case("git-exec-denied", "B", "fixture denied_exec callback denial", self.case_git_exec_denied)
        self.run_case("git-exec-denied-production", "B", "production manifest overreach under no_git", self.case_git_exec_denied_production)
        self.run_case("git-verb-denied", "B", "verb not in allowed_verbs", self.case_git_verb_denied)
        self.run_case("git-manifest-overreach-limit", "B", "manifest max_output_bytes overreach", self.case_git_manifest_overreach_limit)
        self.run_case("git-initialize-version-mismatch", "B", "initialize protocol version mismatch", self.case_git_init_version_mismatch)
        self.run_case("git-bad-adapter-id", "B", "manifest adapter.id != descriptor.id", self.case_git_bad_adapter_id)
        self.run_case("git-unavailable-module", "B", "missing wasm module", self.case_git_unavailable_module)
        self.run_case("git-unavailable-executable", "B", "missing sidecar executable", self.case_git_unavailable_executable)
        self.run_case("git-missing-git-binary", "B", "git missing from PATH", self.case_git_missing_git_binary)

        self.run_case("budget-large", "C", "budget large preserves full status", self.case_budget_large)
        self.run_case("budget-truncates-status", "C", "budget 30 truncates status", self.case_budget_truncates_status)
        self.run_case("budget-tiny-floor", "C", "tiny budget floor marker", self.case_budget_tiny_floor)
        self.run_case("budget-exact-boundary", "C", "exact budget boundary B and B-1", self.case_budget_exact_boundary)
        self.run_case("budget-zero-cli", "C", "budget CLI range exit 2", self.case_budget_zero_cli)
        self.run_case("budget-truncation-adapters-parity", "C", "truncated payload parity across adapters", self.case_budget_truncation_parity)

        self.run_case("receipt-fields-seal", "D", "receipt fields, seal recomputation, timestamps", self.case_receipt_fields_seal)
        self.run_case("receipt-chain-two-commands", "D", "two-command receipt chain", self.case_receipt_chain_two_commands)
        self.run_case("receipt-chain-reset-bench", "D", "receipt chain reset across bench invocations", self.case_receipt_chain_reset_bench)
        self.run_case("receipt-exec-timeout", "D", "exec timeout receipt", self.case_receipt_exec_timeout)
        self.run_case("receipt-stdin", "D", "host/exec stdin receipt", self.case_receipt_stdin)
        self.run_case("receipt-missing-executable", "D", "host/exec missing executable UNAVAILABLE", self.case_receipt_missing_executable)
        self.run_case("receipt-default-cwd", "D", "host/exec default cwd", self.case_receipt_default_cwd)

        self.run_case("wasm-imports-clean", "E", "production WASM imports/exports", self.case_wasm_imports_clean)
        self.run_case("wasm-forbidden-import", "E", "fixture forbidden WASM import rejected", self.case_wasm_forbidden_import)
        self.run_case("wasm-no-wasi-linking", "E", "guest source/WASI linker absence", self.case_wasm_no_wasi_linking)
        self.run_case("wasm-fuel-exhausted", "E", "WASM fuel exhaustion", self.case_wasm_fuel_exhausted)
        self.run_case("wasm-wall-timeout", "E", "WASM epoch wall timeout", self.case_wasm_wall_timeout)
        self.run_case("wasm-memory-limit", "E", "WASM memory limit", self.case_wasm_memory_limit)
        self.run_case("wasm-no-fs-net", "E", "production WASM source audit", self.case_wasm_no_fs_net)

        self.run_case("sidecar-source-audit-python", "F", "Python sidecar static source audit", self.case_audit_python)
        self.run_case("sidecar-source-audit-node", "F", "Node sidecar static source audit", self.case_audit_node)

        self.run_case("lifecycle-initialize-health", "G", "sidecar lifecycle protocol + host lifecycle tests", self.case_lifecycle)
        self.run_case("sidecar-id-collision", "G", "sidecar id type collision", self.case_sidecar_id_collision)
        self.run_case("sidecar-stdout-purity", "G", "sidecar stdout noise rejected", self.case_sidecar_stdout_purity)
        self.run_case("sidecar-invoke-timeout", "G", "slow sidecar invoke timeout and kill", self.case_sidecar_invoke_timeout)
        self.run_case("sidecar-exit-mid-invoke", "G", "sidecar exits after initialize", self.case_sidecar_exit_mid_invoke)
        self.run_case("cli-invoke-timeout-produces-envelope", "G", "production adapter under timeout_short", self.case_cli_timeout_envelope)
        self.run_case("cli-exit-codes", "G", "CLI exit code contract", self.case_cli_exit_codes)
        self.run_case("bench-shape", "G", "bench output shape and summary", self.case_bench_shape)
        self.run_case("bench-persistent-reuse", "G", "bench reuses sidecar process/instance", self.case_bench_persistent_reuse)
        self.run_case("bench-per-iteration-envelope", "G", "bench reuses manifest/initialize", self.case_bench_per_iteration)
        self.run_case("cancel-notification", "G", "cancel notification (optional for G1)", self.case_cancel_notification)

        self.run_case("host-build-offline", "H", "host offline build and wasmtime pin", self.case_host_build)
        self.run_case("guest-build-offline", "H", "guest offline wasm build", self.case_guest_build)
        self.run_case("no-shell-git", "H", "host/sidecar no-shell source audit", self.case_no_shell_git)
        self.run_case("submodule-clean", "H", "grounded-kernel untouched before/after", self.case_submodule_clean)

    # ----- A cases -----

    def case_manifest_parity(self, case):
        manifests = {}
        for adapter in ADAPTERS:
            case.check(adapter["descriptor"].exists(), "descriptor exists: %s" % adapter["descriptor"])
            try:
                manifest = self.probe_manifest(adapter)
            except Exception as exc:  # noqa: BLE001
                case.check(False, "%s manifest probe failed: %s" % (adapter["id"], exc))
                continue
            manifests[adapter["id"]] = manifest
            case.eq(manifest.get("protocol_version"), PROTOCOL_VERSION, "%s manifest protocol_version" % adapter["id"])
            case.eq(set(manifest.keys()), {"protocol_version", "adapter", "verbs", "requested_permissions", "limits"}, "%s manifest top-level keys" % adapter["id"])
            case.eq(manifest.get("adapter"), {
                "id": adapter["id"],
                "language": adapter["language"],
                "transport": adapter["transport"],
            }, "%s manifest adapter" % adapter["id"])
            case.eq(set(manifest.get("verbs", {}).keys()), {"git_status"}, "%s manifest verbs keys" % adapter["id"])
            case.eq(manifest.get("verbs", {}).get("git_status"), EXPECTED_VERB, "%s git_status verb content" % adapter["id"])
            case.eq(manifest.get("requested_permissions"), PERMISSIONS, "%s requested_permissions" % adapter["id"])
            case.eq(manifest.get("limits"), {"max_output_bytes": 1048576}, "%s manifest limits" % adapter["id"])
            # host discovery catalog must agree with the real adapter manifest
            desc_path = adapter["descriptor"]
            if desc_path.exists():
                catalog = self.run_discover(case, desc_path, self.ws["ws_clean"], label="discover[%s]" % adapter["id"])
                if catalog:
                    case.eq(catalog.get("adapter_id"), adapter["id"], "%s catalog adapter_id" % adapter["id"])
                    case.eq(catalog.get("language"), adapter["language"], "%s catalog language" % adapter["id"])
                    case.eq(catalog.get("transport"), adapter["transport"], "%s catalog transport" % adapter["id"])
                    case.eq(catalog.get("requested_permissions"), manifest.get("requested_permissions"), "%s catalog requested_permissions vs manifest" % adapter["id"])
                    case.eq(catalog.get("filtered"), False, "%s catalog filtered false" % adapter["id"])
                    cverbs = catalog.get("verbs") or []
                    if case.check(len(cverbs) == 1, "%s catalog one verb" % adapter["id"]):
                        v = cverbs[0]
                        mv = manifest.get("verbs", {}).get("git_status", {})
                        case.eq(v.get("name"), "git_status", "%s catalog verb name" % adapter["id"])
                        for k in ("summary", "keywords", "required_permissions", "input_schema"):
                            case.eq(v.get(k), mv.get(k), "%s catalog verb.%s vs manifest" % (adapter["id"], k))
        if len(manifests) == 3:
            normed = {}
            for aid, m in manifests.items():
                m2 = copy.deepcopy(m)
                m2.pop("adapter", None)
                normed[aid] = m2
            ids = list(normed.keys())
            for other in ids[1:]:
                case.eq(canonical_json_bytes(normed[other]), canonical_json_bytes(normed[ids[0]]), "manifest parity %s vs %s" % (ids[0], other))
            case.details["manifest_token_estimates"] = {aid: estimate(m) for aid, m in manifests.items()}
            case.details["manifest_sizes_bytes"] = {aid: len(canonical_json_bytes(m)) for aid, m in manifests.items()}
        # host-side manifest test if present (recorded, not required as runner already probes real adapters)
        if self.host_tests:
            matched = [n for n in self.host_tests["tests"] if re.search(r"manifest", n, re.I)]
            case.details["host_manifest_tests"] = [{"name": n, "status": self.host_tests["tests"][n]} for n in matched]

    def case_discover_full(self, case):
        manifests = {a["id"]: self.probe_manifest(a) for a in ADAPTERS}
        for adapter in ADAPTERS:
            cat = self.run_discover(case, adapter["descriptor"], self.ws["ws_clean"], label="discover-full[%s]" % adapter["id"])
            if not cat:
                continue
            case.eq(cat.get("adapter_id"), adapter["id"], "%s adapter_id" % adapter["id"])
            case.eq(cat.get("language"), adapter["language"], "%s language" % adapter["id"])
            case.eq(cat.get("transport"), adapter["transport"], "%s transport" % adapter["id"])
            case.eq(cat.get("filtered"), False, "%s filtered" % adapter["id"])
            case.eq(len(cat.get("verbs", [])), 1, "%s one verb" % adapter["id"])
            cat_est = estimate({k: v for k, v in cat.items() if k != "token_estimate"})
            case.eq(cat.get("token_estimate"), cat_est, "%s token_estimate recomputed" % adapter["id"])
            case.check(cat_est < estimate(manifests[adapter["id"]]), "%s catalog estimate < manifest estimate" % adapter["id"])
            case.details.setdefault("catalogs", {})[adapter["id"]] = {
                "token_estimate": cat.get("token_estimate"),
                "bytes": len(canonical_json_bytes(cat)),
                "manifest_estimate": estimate(manifests[adapter["id"]]),
            }
        # verb/requested_permissions parity across adapters
        cats = []
        for adapter in ADAPTERS:
            cat = self.run_discover(case, adapter["descriptor"], self.ws["ws_clean"], label="discover-parity[%s]" % adapter["id"])
            if cat:
                cats.append((adapter["id"], {"verbs": cat.get("verbs"), "requested_permissions": cat.get("requested_permissions")}))
        for i in range(1, len(cats)):
            case.eq(canonical_json_bytes(cats[i][1]), canonical_json_bytes(cats[0][1]), "catalog parity %s vs %s" % (cats[0][0], cats[i][0]))

    def case_discover_task_match(self, case):
        for adapter in ADAPTERS:
            cat = self.run_discover(case, adapter["descriptor"], self.ws["ws_clean"], task="show git working tree changes", label="discover-match[%s]" % adapter["id"])
            if cat:
                case.eq(cat.get("filtered"), True, "%s filtered" % adapter["id"])
                case.eq([v.get("name") for v in cat.get("verbs", [])], ["git_status"], "%s verbs" % adapter["id"])
                case.eq(cat.get("token_estimate"), estimate({k: v for k, v in cat.items() if k != "token_estimate"}), "%s token_estimate" % adapter["id"])

    def case_discover_task_keyword(self, case):
        for adapter in ADAPTERS:
            cat = self.run_discover(case, adapter["descriptor"], self.ws["ws_clean"], task="repository", label="discover-keyword[%s]" % adapter["id"])
            if cat:
                case.eq(cat.get("filtered"), True, "%s filtered" % adapter["id"])
                case.eq([v.get("name") for v in cat.get("verbs", [])], ["git_status"], "%s verbs" % adapter["id"])

    def case_discover_task_nomatch(self, case):
        for task in ("zzzqqq", "ab"):
            for adapter in ADAPTERS:
                cat = self.run_discover(case, adapter["descriptor"], self.ws["ws_clean"], task=task, label="discover-nomatch[%s,%s]" % (adapter["id"], task))
                if cat:
                    case.eq(cat.get("filtered"), True, "%s/%s filtered" % (adapter["id"], task))
                    case.eq([v.get("name") for v in cat.get("verbs", [])], ["git_status"], "%s/%s fallback verbs" % (adapter["id"], task))
                    case.eq(cat.get("token_estimate"), estimate({k: v for k, v in cat.items() if k != "token_estimate"}), "%s/%s token_estimate" % (adapter["id"], task))

    def case_discover_bad_descriptor(self, case):
        ddir = self.tmp_root / "bad-descriptors"
        ddir.mkdir(exist_ok=True)
        bad1 = ddir / "missing-id.json"
        bad1.write_text(json.dumps({"kind": "sidecar", "command": ["node"], "source_paths": ["x"]}), encoding="utf-8")
        bad2 = ddir / "wasm-with-command.json"
        bad2.write_text(json.dumps({"id": "x", "kind": "wasm", "module": "x.wasm", "command": ["node"], "source_paths": ["x"]}), encoding="utf-8")
        policy = self.ensure_policy(self.ws["ws_clean"], "default")
        for desc in (bad1, bad2):
            rc, stdout, stderr, elapsed = self.run_cmd(
                [str(HOST_BIN), "discover", "--adapter", str(desc), "--policy", str(policy)],
                cwd=REPO_ROOT, env=self.base_env(), timeout=30,
            )
            case.eq(rc, 2, "bad descriptor %s exit 2" % desc.name)
            case.eq(stdout, "", "bad descriptor %s stdout empty" % desc.name)
            case.check(len(stderr.strip()) > 0, "bad descriptor %s stderr non-empty" % desc.name)

    def case_discover_bad_policy(self, case):
        pdir = self.tmp_root / "bad-policies"
        pdir.mkdir(exist_ok=True)
        base = self.policy_obj(self.ws["ws_clean"], "default")
        bads = []
        p1 = copy.deepcopy(base); p1["permissions"]["network"] = ["example.com"]
        bads.append(("network", p1))
        p2 = copy.deepcopy(base); p2["protocol_version"] = "gkh-adapter/0.9"
        bads.append(("version", p2))
        p3 = copy.deepcopy(base); p3["workspace"] = str(self.tmp_root / "does-not-exist-ws")
        bads.append(("workspace", p3))
        desc = ADAPTERS[0]["descriptor"]
        for name, obj in bads:
            pp = pdir / (name + ".json")
            pp.write_text(json.dumps(obj), encoding="utf-8")
            rc, stdout, stderr, elapsed = self.run_cmd(
                [str(HOST_BIN), "discover", "--adapter", str(desc), "--policy", str(pp)],
                cwd=REPO_ROOT, env=self.base_env(), timeout=30,
            )
            case.eq(rc, 2, "bad policy %s exit 2" % name)
            case.eq(stdout, "", "bad policy %s stdout empty" % name)
            case.check(len(stderr.strip()) > 0, "bad policy %s stderr non-empty" % name)

    def case_version(self, case):
        rc, stdout, stderr, elapsed = self.run_cmd([str(HOST_BIN), "--version"], cwd=REPO_ROOT, env=self.base_env(), timeout=10)
        case.eq(rc, 0, "--version exit code")
        case.eq(stdout, "gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n", "--version stdout exact")

    # ----- B cases -----

    def expected_receipt_clean(self):
        return {
            "argv": ["git", "status", "--porcelain", "-b"],
            "cwd": "<WS>",
            "returncode": 0,
            "stdout": "## main\n",
            "stderr": "",
            "started_at": "<TIMESTAMP>",
            "duration_ms": "<DURATION>",
            "timed_out": False,
            "stdin": "",
            "sha256": "<SHA256>",
            "prev_sha256": "",
        }

    def case_git_clean(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(
                case, adapter, self.ws["ws_clean"], {}, label="git-clean[%s]" % adapter["id"],
                adapter_meta=adapter,
                expect_payload={"available": True, "path": "<WS>", "status": "## main\n"},
            )
            if res["raw"] is None:
                continue
            env = res["raw"]
            case.eq(env.get("ok"), True, "%s ok" % adapter["id"])
            case.eq(env.get("verb"), "git_status", "%s verb" % adapter["id"])
            case.eq(env.get("budget"), 400, "%s budget" % adapter["id"])
            case.eq(env.get("truncated"), False, "%s truncated" % adapter["id"])
            case.eq(env.get("token_estimate"), estimate(env.get("payload")), "%s token_estimate" % adapter["id"])
            prov = env.get("provenance") or {}
            case.eq(prov.get("events"), [], "%s events empty" % adapter["id"])
            cmds = prov.get("commands") or []
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if len(cmds) == 1:
                norm_rec = res["norm"]["provenance"]["commands"][0]
                case.eq(norm_rec, self.expected_receipt_clean(), "%s normalized receipt" % adapter["id"])
                case.eq(cmds[0].get("argv"), ["git", "status", "--porcelain", "-b"], "%s argv" % adapter["id"])
                case.eq(cmds[0].get("cwd"), str(self.ws["ws_clean"]), "%s cwd raw" % adapter["id"])
                case.eq(cmds[0].get("returncode"), 0, "%s returncode" % adapter["id"])
                case.eq(cmds[0].get("stdout"), "## main\n", "%s receipt stdout" % adapter["id"])
                case.eq(cmds[0].get("stderr"), "", "%s receipt stderr" % adapter["id"])
                case.eq(cmds[0].get("timed_out"), False, "%s timed_out" % adapter["id"])
                case.eq(cmds[0].get("stdin"), "", "%s stdin" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
            case.adapter_note(adapter["id"], {"ok": env.get("ok"), "elapsed_ms": round(res["elapsed"] * 1000, 3), "receipts": len(cmds)})
        self.assert_parity(case, norms, "git-clean")

    def assert_parity(self, case, norms, label):
        ids = [a["id"] for a in ADAPTERS if a["id"] in norms]
        for other in ids[1:]:
            case.eq(canonical_json_bytes(norms[other]), canonical_json_bytes(norms[ids[0]]), "%s parity %s vs %s" % (label, ids[0], other))

    def case_git_clean_explicit(self, case):
        for adapter in ADAPTERS:
            base = self.invoke(case, adapter, self.ws["ws_clean"], {}, label="git-clean-base[%s]" % adapter["id"])
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, label="git-clean-explicit[%s]" % adapter["id"])
            if base["norm"] and res["norm"]:
                case.eq(canonical_json_bytes(self.strip_adapter_identity(res["norm"])), canonical_json_bytes(self.strip_adapter_identity(base["norm"])), "%s explicit path envelope identical" % adapter["id"])

    def case_git_dirty(self, case):
        expected_status = "## main\n M a.txt\n?? new.txt\n"
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_dirty"], {"path": "."}, label="git-dirty[%s]" % adapter["id"],
                              adapter_meta=adapter,
                              expect_payload={"available": True, "path": "<WS>", "status": expected_status})
            if res["raw"] is None:
                continue
            env = res["raw"]
            case.eq(env.get("ok"), True, "%s ok" % adapter["id"])
            cmds = env["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(cmds[0].get("stdout"), expected_status, "%s receipt stdout" % adapter["id"])
                case.eq(cmds[0].get("returncode"), 0, "%s receipt returncode" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-dirty")

    def case_git_subdir(self, case):
        expected_status = self.expected["subdir_status"]
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_subdir"], {"path": "sub"}, label="git-subdir[%s]" % adapter["id"])
            if res["raw"] is None:
                continue
            payload = res["norm"].get("payload") or {}
            case.eq(payload.get("available"), True, "%s available" % adapter["id"])
            case.eq(payload.get("path"), "<WS>/sub", "%s payload path" % adapter["id"])
            case.eq(payload.get("status"), expected_status, "%s payload status == direct git" % adapter["id"])
            cmds = res["raw"]["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(res["norm"]["provenance"]["commands"][0].get("cwd"), "<WS>/sub", "%s receipt cwd" % adapter["id"])
                case.eq(cmds[0].get("stdout"), expected_status, "%s receipt stdout" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-subdir")

    def case_git_nongit(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_nongit"], {"path": "notrepo"}, label="git-nongit[%s]" % adapter["id"])
            if res["raw"] is None:
                continue
            env = res["raw"]
            case.eq(env.get("ok"), False, "%s ok false" % adapter["id"])
            case.check("payload" in env and "error" not in env, "%s payload envelope" % adapter["id"])
            payload = res["norm"].get("payload") or {}
            case.eq(payload.get("available"), False, "%s available false" % adapter["id"])
            case.eq(payload.get("status"), "", "%s status empty" % adapter["id"])
            case.eq(payload.get("path"), "<WS>/notrepo", "%s payload path" % adapter["id"])
            err = payload.get("error", "")
            case.check(isinstance(err, str) and len(err) > 0, "%s payload error nonempty" % adapter["id"])
            case.check("not a git repository" in err.lower(), "%s payload error mentions not a git repository: %r" % (adapter["id"], short(err, 120)))
            case.eq(env["provenance"]["events"], [], "%s events empty" % adapter["id"])
            cmds = env["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(cmds[0].get("returncode"), 128, "%s returncode 128" % adapter["id"])
                case.eq(cmds[0].get("stdout"), "", "%s stdout empty" % adapter["id"])
                case.eq(cmds[0].get("timed_out"), False, "%s timed_out false" % adapter["id"])
                case.eq(res["norm"]["provenance"]["commands"][0].get("stderr"), payload.get("error"), "%s receipt stderr == payload.error" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-nongit")

    def case_git_unknown_verb(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, verb="git_diff", label="unknown-verb[%s]" % adapter["id"])
            if res["raw"] is None:
                continue
            env = res["raw"]
            case.eq(env.get("verb"), "git_diff", "%s verb" % adapter["id"])
            case.check(self.expect_error_fields(case, env, "UNKNOWN_VERB", "%s" % adapter["id"]), "%s unknown verb error" % adapter["id"])
            case.eq(env.get("token_estimate"), 0, "%s token_estimate 0" % adapter["id"])
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            case.eq(env["provenance"]["events"], [], "%s events empty" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-unknown-verb")

    def expect_error_fields(self, case, env, code, label):
        ok = True
        ok = case.check("error" in env and "payload" not in env, "%s expected error envelope, got payload" % label) and ok
        if "error" in env:
            ok = case.eq(env["error"].get("code"), code, "%s error.code" % label) and ok
        return ok

    def _simple_invalid_args(self, case, args, label):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], args, label="%s[%s]" % (label, adapter["id"]))
            if res["raw"] is None:
                continue
            self.expect_error_fields(case, res["raw"], "INVALID_ARGS", "%s[%s]" % (label, adapter["id"]))
            case.eq(res["raw"].get("verb"), "git_status", "%s verb" % adapter["id"])
            case.eq(res["raw"]["provenance"]["commands"], [], "%s commands empty" % adapter["id"])

    def case_git_invalid_args_type(self, case):
        self._simple_invalid_args(case, {"path": 3}, "invalid-args-type")

    def case_git_invalid_args_empty(self, case):
        self._simple_invalid_args(case, {"path": ""}, "invalid-args-empty")

    def case_git_invalid_args_extra(self, case):
        self._simple_invalid_args(case, {"path": ".", "extra": 1}, "invalid-args-extra")

    def case_git_invalid_args_array(self, case):
        for adapter in ADAPTERS:
            self.invoke(case, adapter, self.ws["ws_clean"], "[]", expected_exit=2, label="invalid-args-array[%s]" % adapter["id"])

    def case_git_invalid_args_badjson(self, case):
        for adapter in ADAPTERS:
            self.invoke(case, adapter, self.ws["ws_clean"], "{", expected_exit=2, label="invalid-args-badjson[%s]" % adapter["id"])

    def case_git_path_not_found(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "does-not-exist"}, label="path-not-found[%s]" % adapter["id"])
            if res["raw"]:
                self.expect_error_fields(case, res["raw"], "PATH_NOT_FOUND", "path-not-found[%s]" % adapter["id"])
                case.eq(res["raw"]["provenance"]["commands"], [], "%s commands empty" % adapter["id"])

    def case_git_path_is_file(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "a.txt"}, label="path-is-file[%s]" % adapter["id"])
            if res["raw"]:
                self.expect_error_fields(case, res["raw"], "INVALID_ARGS", "path-is-file[%s]" % adapter["id"])
                case.eq(res["raw"]["provenance"]["commands"], [], "%s commands empty" % adapter["id"])

    def case_git_path_outside_rel(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "../outside"}, label="outside-rel[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            self.expect_error_fields(case, env, "PATH_OUTSIDE_WORKSPACE", "outside-rel[%s]" % adapter["id"])
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            expected_events = [{
                "type": "permission_denied",
                "permission": "fs_read",
                "target": "../outside",
                "verb": "git_status",
                "message": "<MSG>",
            }]
            case.eq(res["norm"]["provenance"]["events"], expected_events, "%s events exact" % adapter["id"])

    def case_git_path_outside_abs(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": str(self.outside)}, label="outside-abs[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            self.expect_error_fields(case, env, "PATH_OUTSIDE_WORKSPACE", "outside-abs[%s]" % adapter["id"])
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            events = res["norm"]["provenance"]["events"]
            case.eq(len(events), 1, "%s one event" % adapter["id"])
            if events:
                ev = events[0]
                case.eq(ev.get("type"), "permission_denied", "%s event type" % adapter["id"])
                case.eq(ev.get("permission"), "fs_read", "%s event permission" % adapter["id"])
                case.eq(ev.get("target"), "<TMP>/outside", "%s event target raw abs path normalized" % adapter["id"])
                case.eq(ev.get("verb"), "git_status", "%s event verb" % adapter["id"])
                case.eq(ev.get("message"), "<MSG>", "%s event message normalized" % adapter["id"])

    def case_git_path_symlink_escape(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_symlink"], {"path": "escape"}, label="symlink-escape[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            self.expect_error_fields(case, env, "PATH_OUTSIDE_WORKSPACE", "symlink-escape[%s]" % adapter["id"])
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            events = res["norm"]["provenance"]["events"]
            case.eq(len(events), 1, "%s one event" % adapter["id"])
            if events:
                ev = events[0]
                case.eq(ev.get("permission"), "fs_read", "%s event permission" % adapter["id"])
                case.eq(ev.get("target"), "escape", "%s event target" % adapter["id"])
                case.eq(ev.get("verb"), "git_status", "%s event verb" % adapter["id"])

    def case_git_exec_denied(self, case):
        res = self.invoke(case, self.fixture_descriptor("denied_exec"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="no_git", label="fixture denied_exec")
        if not res["raw"]:
            return
        env = res["raw"]
        case.check(self.expect_error_fields(case, env, "CAPABILITY_DENIED", "denied_exec"), "denied_exec error")
        case.eq(env.get("error", {}).get("target"), "git", "denied_exec error.target")
        case.eq(env["provenance"]["commands"], [], "denied_exec commands empty")
        case.eq(res["norm"]["provenance"]["events"], [{
            "type": "permission_denied",
            "permission": "exec",
            "target": "git",
            "verb": "git_status",
            "message": "<MSG>",
        }], "denied_exec events exact")

    def case_git_exec_denied_production(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, policy_variant="no_git", label="exec-denied-prod[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            case.check(self.expect_error_fields(case, env, "CAPABILITY_DENIED", "exec-denied-prod[%s]" % adapter["id"]), "prod exec denied")
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            events = res["norm"]["provenance"]["events"]
            matched = [e for e in events if e.get("permission") == "exec" and e.get("target") == "git"]
            case.check(len(matched) >= 1, "%s event permission exec target git (got %s)" % (adapter["id"], short(events)))
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-exec-denied-production")

    def case_git_verb_denied(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, policy_variant="verb_denied", label="verb-denied[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            case.check(self.expect_error_fields(case, env, "CAPABILITY_DENIED", "verb-denied[%s]" % adapter["id"]), "verb denied")
            case.eq(env.get("error", {}).get("target"), "git_status", "%s error.target" % adapter["id"])
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            events = res["norm"]["provenance"]["events"]
            matched = [e for e in events if e.get("permission") == "verb" and e.get("target") == "git_status"]
            case.check(len(matched) >= 1, "%s event permission verb target git_status (got %s)" % (adapter["id"], short(events)))
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "git-verb-denied")

    def case_git_manifest_overreach_limit(self, case):
        logfile = self.tmp_root / "overreach_call_log.txt"
        res = self.invoke(case, self.fixture_descriptor("overreach_limit"), self.ws["ws_clean"], {"path": "."},
                          env_extra={"GKH_FIXTURE_CALL_LOG": str(logfile)}, label="fixture overreach_limit")
        if res["raw"]:
            env = res["raw"]
            case.check(self.expect_error_fields(case, env, "CAPABILITY_DENIED", "overreach_limit"), "overreach error")
            case.eq(env["provenance"]["commands"], [], "overreach commands empty")
            events = res["norm"]["provenance"]["events"]
            matched = [e for e in events if e.get("permission") == "limits" and e.get("target") == "max_output_bytes"]
            case.check(len(matched) >= 1, "overreach event permission limits target max_output_bytes (got %s)" % short(events))
        log_text = logfile.read_text(encoding="utf-8") if logfile.exists() else ""
        case.check("METHOD invoke" not in log_text, "overreach fixture invoke must never be called (log=%r)" % short(log_text, 300))

    def case_git_init_version_mismatch(self, case):
        res = self.invoke(case, self.fixture_descriptor("init_version_mismatch"), self.ws["ws_clean"], {"path": "."}, label="fixture init_version_mismatch")
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "PROTOCOL_ERROR", "init_version_mismatch"), "init version mismatch")
            case.eq(res["raw"]["provenance"]["commands"], [], "commands empty")

    def case_git_bad_adapter_id(self, case):
        res = self.invoke(case, self.fixture_descriptor("bad_adapter_id"), self.ws["ws_clean"], {"path": "."}, label="fixture bad_adapter_id")
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "PROTOCOL_ERROR", "bad_adapter_id"), "bad adapter id")
            case.eq(res["raw"]["provenance"]["commands"], [], "commands empty")

    def case_git_unavailable_module(self, case):
        ddir = self.tmp_root / "missing-module-desc"
        ddir.mkdir(exist_ok=True)
        desc = ddir / "descriptor.json"
        desc.write_text(json.dumps({
            "id": "missing-module",
            "kind": "wasm",
            "module": "does-not-exist.wasm",
            "source_paths": ["does-not-exist.wasm"],
        }), encoding="utf-8")
        res = self.invoke(case, desc, self.ws["ws_clean"], {"path": "."}, label="missing wasm module")
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "UNAVAILABLE", "missing-module"), "missing module UNAVAILABLE")
            case.eq(res["raw"]["provenance"]["commands"], [], "commands empty")

    def case_git_unavailable_executable(self, case):
        ddir = self.tmp_root / "missing-exec-desc"
        ddir.mkdir(exist_ok=True)
        desc = ddir / "descriptor.json"
        desc.write_text(json.dumps({
            "id": "missing-exec",
            "kind": "sidecar",
            "command": ["/nonexistent/bin"],
            "source_paths": ["nonexistent"],
        }), encoding="utf-8")
        res = self.invoke(case, desc, self.ws["ws_clean"], {"path": "."}, label="missing sidecar executable")
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "UNAVAILABLE", "missing-exec"), "missing executable UNAVAILABLE")
            case.eq(res["raw"]["provenance"]["commands"], [], "commands empty")

    def case_git_missing_git_binary(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."},
                              env_extra={"PATH": str(self.path_node)}, label="missing-git-binary[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            case.check(self.expect_error_fields(case, env, "UNAVAILABLE", "missing-git[%s]" % adapter["id"]), "missing git UNAVAILABLE")
            case.eq(env["provenance"]["commands"], [], "%s commands empty" % adapter["id"])
            case.eq(env["provenance"]["events"], [], "%s events empty" % adapter["id"])

    # ----- C cases -----

    def case_budget_large(self, case):
        full = self.expected["full_many_status"]
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_many"], {"path": "."}, budget=5000, label="budget-large[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            case.eq(env.get("ok"), True, "%s ok" % adapter["id"])
            case.eq(env.get("truncated"), False, "%s truncated false" % adapter["id"])
            case.check("truncation_note" not in env, "%s no envelope truncation_note" % adapter["id"])
            payload = env["payload"]
            case.check("truncation_note" not in payload and "truncated" not in payload, "%s no payload truncation fields" % adapter["id"])
            case.eq(payload.get("status"), full, "%s full status" % adapter["id"])
            case.eq(env.get("token_estimate"), estimate(payload), "%s token_estimate" % adapter["id"])
            cmds = env["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(cmds[0].get("stdout"), full, "%s receipt full stdout" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "budget-large")

    def case_budget_truncates_status(self, case):
        full = self.expected["full_many_status"]
        marker = TRUNCATION_NOTE.format(budget=30)
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_many"], {"path": "."}, budget=30, label="budget-30[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            payload = env.get("payload") or {}
            case.eq(env.get("truncated"), True, "%s truncated true" % adapter["id"])
            case.eq(env.get("truncation_note"), marker, "%s envelope truncation_note exact" % adapter["id"])
            case.eq(payload.get("truncated"), True, "%s payload.truncated true" % adapter["id"])
            case.eq(payload.get("truncation_note"), marker, "%s payload.truncation_note exact" % adapter["id"])
            case.eq(payload.get("available"), True, "%s payload.available" % adapter["id"])
            case.eq(res["norm"].get("payload", {}).get("path"), "<WS>", "%s payload.path" % adapter["id"])
            case.check("error" not in payload, "%s payload.error absent" % adapter["id"])
            status = payload.get("status")
            case.check(isinstance(status, str) and len(status) > 0, "%s payload.status nonempty" % adapter["id"])
            case.check(isinstance(status, str) and full.startswith(status) and len(status) < len(full), "%s payload.status strict prefix of full" % adapter["id"])
            case.eq(env.get("token_estimate"), estimate(payload), "%s token_estimate == estimate(raw payload)" % adapter["id"])
            case.eq(env.get("ok"), "error" not in payload, "%s ok mirrors payload.error" % adapter["id"])
            cmds = env["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(cmds[0].get("stdout"), full, "%s receipt stdout full untruncated" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
            case.adapter_note(adapter["id"], {"status_len": len(status) if isinstance(status, str) else None, "token_estimate": env.get("token_estimate")})
        self.assert_parity(case, norms, "budget-truncates-status")

    def case_budget_tiny_floor(self, case):
        marker = TRUNCATION_NOTE.format(budget=1)
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, budget=1, label="budget-1[%s]" % adapter["id"])
            if not res["raw"]:
                continue
            env = res["raw"]
            case.eq(env.get("truncated"), True, "%s truncated true" % adapter["id"])
            case.eq(env.get("truncation_note"), marker, "%s envelope marker never removed" % adapter["id"])
            case.eq((env.get("payload") or {}).get("truncation_note"), marker, "%s payload marker never removed" % adapter["id"])
            case.eq(env.get("token_estimate"), estimate(env.get("payload")), "%s token_estimate" % adapter["id"])
            cmds = env["provenance"]["commands"]
            case.eq(len(cmds), 1, "%s one receipt" % adapter["id"])
            if cmds:
                case.eq(cmds[0].get("stdout"), "## main\n", "%s receipt stdout full" % adapter["id"])
            norms[adapter["id"]] = self.strip_adapter_identity(res["norm"])
        self.assert_parity(case, norms, "budget-tiny-floor")

    def case_budget_exact_boundary(self, case):
        for adapter in ADAPTERS:
            base = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, budget=5000, label="boundary-base[%s]" % adapter["id"])
            if not base["raw"]:
                continue
            payload = base["raw"]["payload"]
            B = estimate(payload)
            case.check(B >= 1, "%s computed B >= 1" % adapter["id"])
            at_b = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, budget=B, label="boundary-B[%s]" % adapter["id"])
            if at_b["raw"]:
                case.eq(at_b["raw"].get("truncated"), False, "%s budget B=%d truncated false" % (adapter["id"], B))
                case.eq(at_b["norm"].get("payload"), base["norm"].get("payload"), "%s budget B payload identical" % adapter["id"])
            if B - 1 >= 1:
                below = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, budget=B - 1, label="boundary-B-1[%s]" % adapter["id"])
                if below["raw"]:
                    env = below["raw"]
                    if env.get("truncated"):
                        case.check(isinstance(env.get("truncation_note"), str) and len(env.get("truncation_note", "")) > 0, "%s B-1 truncated has note" % adapter["id"])
                    case.eq(env.get("token_estimate"), estimate(env.get("payload")), "%s B-1 token_estimate" % adapter["id"])
                    case.adapter_note(adapter["id"], {"B": B, "truncated_at_B_minus_1": env.get("truncated")})

    def case_budget_zero_cli(self, case):
        desc = ADAPTERS[0]["descriptor"]
        for budget in (0, 1000001):
            rc, stdout, stderr, elapsed = self.invoke_raw(desc, self.ws["ws_clean"], {"path": "."}, budget=budget)
            case.eq(rc, 2, "budget %d exit 2" % budget)
            case.eq(stdout, "", "budget %d stdout empty" % budget)
            case.check(len(stderr.strip()) > 0, "budget %d stderr non-empty" % budget)

    def case_budget_truncation_parity(self, case):
        norms = {}
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_many"], {"path": "."}, budget=30, label="trunc-parity[%s]" % adapter["id"])
            if res["norm"]:
                norms[adapter["id"]] = {
                    "payload": res["norm"].get("payload"),
                    "commands": res["norm"].get("provenance", {}).get("commands"),
                    "truncated": res["norm"].get("truncated"),
                    "truncation_note": res["norm"].get("truncation_note"),
                    "token_estimate": res["norm"].get("token_estimate"),
                }
        self.assert_parity(case, norms, "budget-truncation-parity")

    # ----- D cases -----

    def case_receipt_fields_seal(self, case):
        for adapter in ADAPTERS:
            for ws_key, label in (("ws_clean", "clean"), ("ws_dirty", "dirty")):
                res = self.invoke(case, adapter, self.ws[ws_key], {"path": "."}, label="receipt-fields[%s,%s]" % (adapter["id"], label))
                if not res["raw"]:
                    continue
                env = res["raw"]
                cmds = env["provenance"]["commands"]
                case.eq(len(cmds), 1, "%s/%s one receipt" % (adapter["id"], label))
                if not cmds:
                    continue
                rec = cmds[0]
                case.eq(sorted(rec.keys()), sorted(RECEIPT_KEYS), "%s/%s receipt keys exact" % (adapter["id"], label))
                case.eq(res["info"]["seals_valid"], True, "%s/%s seal recomputation valid" % (adapter["id"], label))
                case.eq(res["info"]["chain_valid"], True, "%s/%s chain valid" % (adapter["id"], label))
                case.eq(rec.get("prev_sha256"), "", "%s/%s first prev_sha256 empty" % (adapter["id"], label))
                try:
                    started = datetime.datetime.strptime(rec["started_at"], "%Y-%m-%dT%H:%M:%S.%f%z")
                    stamped = datetime.datetime.strptime(env["provenance"]["timestamp"], "%Y-%m-%dT%H:%M:%S.%f%z")
                    case.check(started <= stamped, "%s/%s started_at <= timestamp" % (adapter["id"], label))
                except Exception as exc:  # noqa: BLE001
                    case.check(False, "%s/%s timestamp parse failed: %s" % (adapter["id"], label, exc))
                case.check(isinstance(rec.get("duration_ms"), int) and rec.get("duration_ms") >= 0, "%s/%s duration >= 0" % (adapter["id"], label))
                case.details.setdefault("seal_assertions", []).append({
                    "adapter": adapter["id"], "case": label,
                    "hash_valid": res["info"]["seals_valid"], "chain_valid": res["info"]["chain_valid"],
                })
        # host deterministic seal test vector
        self.require_host_tests(case, [r"receipt_seal", r"seal.*oracle", r"seal"], "receipt-fields-seal")

    def case_receipt_chain_two_commands(self, case):
        res = self.invoke(case, self.fixture_descriptor("two_exec"), self.ws["ws_stdin"], {"path": "."}, label="fixture two_exec")
        if not res["raw"]:
            return
        env = res["raw"]
        case.eq(res["norm"].get("payload"), {"available": True, "status": "## main\n", "second_available": True}, "two_exec payload")
        cmds = env["provenance"]["commands"]
        case.eq(len(cmds), 2, "two_exec exactly 2 receipts")
        if len(cmds) == 2:
            case.eq(cmds[0].get("prev_sha256"), "", "receipt[0].prev_sha256 == ''")
            case.eq(cmds[1].get("prev_sha256"), cmds[0].get("sha256"), "receipt[1].prev_sha256 == receipt[0].sha256")
            for i, rec in enumerate(cmds):
                case.eq(rec.get("argv"), ["git", "status", "--porcelain", "-b"], "receipt[%d].argv" % i)
                case.eq(res["norm"]["provenance"]["commands"][i].get("cwd"), "<WS>", "receipt[%d].cwd" % i)
            case.eq(res["info"]["seals_valid"], True, "two_exec seals valid")
            case.eq(res["info"]["chain_valid"], True, "two_exec chain valid")

    def case_receipt_chain_reset_bench(self, case):
        self.require_host_tests(case, [r"chain", r"bench.*persist"], "receipt-chain-reset-bench", require=False)
        # Genuine CLI bench test: fixture two_exec logs the prev_sha256/sha256 of
        # both host/exec receipts observed in each bench invocation. Every
        # invocation must start a fresh chain (first prev_sha256 == "").
        logfile = self.tmp_root / "bench_chain_reset.log"
        if logfile.exists():
            logfile.unlink()
        rc, out, err, elapsed = self.bench_raw(
            self.fixture_descriptor("two_exec"), self.ws["ws_stdin"], {"path": "."}, 3,
            env_extra={"GKH_FIXTURE_CALL_LOG": str(logfile)},
        )
        parsed = self.parse_one_line_json(case, rc, out, err, "chain-reset-bench-fixture", check_canonical=False)
        if parsed:
            case.eq(parsed.get("iterations"), 3, "chain reset bench iterations")
            case.eq(parsed.get("ok_count"), 3, "chain reset bench ok_count")
            case.eq(parsed.get("error_count"), 0, "chain reset bench error_count")
        pairs = []
        if logfile.exists():
            for line in logfile.read_text(encoding="utf-8").splitlines():
                if line.startswith("PAIR|"):
                    parts = line.split("|")
                    if len(parts) == 5:
                        pairs.append((parts[1], parts[2], parts[3], parts[4]))
                    else:
                        case.check(False, "chain reset PAIR malformed: %r" % line)
        case.eq(len(pairs), 3, "chain reset bench observed 3 invocation receipt pairs (got %s)" % short(pairs, 300))
        for idx, parts in enumerate(pairs):
            p1, s1, p2, s2 = parts
            case.eq(p1, "", "invocation %d receipt[0].prev_sha256 == ''" % idx)
            case.check(bool(SHA_RE.match(s1)) and bool(SHA_RE.match(s2)), "invocation %d receipt hashes valid hex" % idx)
            case.eq(p2, s1, "invocation %d receipt[1].prev_sha256 == receipt[0].sha256" % idx)

    def case_receipt_exec_timeout(self, case):
        self.require_host_tests(case, [r"exec_timeout", r"timeout.*exec", r"receipt.*timeout", r"sleep"], "receipt-exec-timeout")
        res = self.invoke(case, self.fixture_descriptor("sleep_exec"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="sleep_allowed", label="fixture sleep_exec")
        case.check(res["elapsed"] < 2.0, "sleep_exec elapsed %.3fs < 2s" % res["elapsed"])
        if not res["raw"]:
            return
        cmds = res["raw"]["provenance"]["commands"]
        case.eq(len(cmds), 1, "sleep_exec one receipt")
        if not cmds:
            return
        rec = cmds[0]
        case.eq(rec.get("returncode"), -1, "timeout returncode -1")
        case.eq(rec.get("timed_out"), True, "timeout timed_out true")
        marker = "\n[grounded-kernel] TIMEOUT after 0.15s; output above is partial."
        case.check(isinstance(rec.get("stderr"), str) and rec["stderr"].endswith(marker), "timeout stderr marker exact suffix (got %r)" % short(rec.get("stderr"), 200))
        case.eq(res["info"]["seals_valid"], True, "timeout receipt seal valid")
        case.eq(res["info"]["chain_valid"], True, "timeout receipt chain valid")
        # host unit test timeout elapsed/process group covered by matched host test

    def case_receipt_stdin(self, case):
        self.require_host_tests(case, [r"stdin"], "receipt-stdin")
        res = self.invoke(case, self.fixture_descriptor("exec_stdin"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="cat_allowed", label="fixture exec_stdin", expect_payload={"available": True, "path": "<WS>", "status": "hello\n"})
        if not res["raw"]:
            return
        cmds = res["raw"]["provenance"]["commands"]
        case.eq(len(cmds), 1, "exec_stdin one receipt")
        if cmds:
            rec = cmds[0]
            case.eq(rec.get("stdin"), "hello\n", "exec_stdin receipt.stdin")
            case.eq(rec.get("stdout"), "hello\n", "exec_stdin receipt.stdout child received stdin")
            case.eq(rec.get("returncode"), 0, "exec_stdin returncode")
            case.eq(res["info"]["seals_valid"], True, "exec_stdin seal valid")

    def case_receipt_missing_executable(self, case):
        self.require_host_tests(case, [r"missing_exec", r"missing.*exec", r"unavailable.*exec", r"exec.*unavailable"], "receipt-missing-executable")
        res = self.invoke(case, self.fixture_descriptor("missing_executable"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="missing_exec_allowed", label="fixture missing_executable")
        if not res["raw"]:
            return
        env = res["raw"]
        case.check(self.expect_error_fields(case, env, "UNAVAILABLE", "missing_executable"), "missing executable UNAVAILABLE")
        case.eq(env["provenance"]["commands"], [], "missing executable no receipt")
        case.eq(env["provenance"]["events"], [], "missing executable no event")

    def case_receipt_default_cwd(self, case):
        self.require_host_tests(case, [r"default_cwd", r"cwd_default", r"default.*cwd"], "receipt-default-cwd")
        res = self.invoke(case, self.fixture_descriptor("default_cwd"), self.ws["ws_clean"], {"path": "."}, label="fixture default_cwd")
        if not res["raw"]:
            return
        case.eq(res["norm"].get("payload"), {"available": True, "path": "<WS>", "status": "## main\n"}, "default_cwd payload")
        cmds = res["raw"]["provenance"]["commands"]
        case.eq(len(cmds), 1, "default_cwd one receipt")
        if cmds:
            case.eq(cmds[0].get("cwd"), str(self.ws["ws_clean"]), "default_cwd receipt.cwd == canonical workspace")
            case.eq(res["info"]["seals_valid"], True, "default_cwd seal valid")

    # ----- E cases -----

    def case_wasm_imports_clean(self, case):
        adapter = [a for a in ADAPTERS if a["kind"] == "wasm"][0]
        descriptor = json.loads(adapter["descriptor"].read_text(encoding="utf-8"))
        module_path = Path(descriptor["module"])
        if not module_path.is_absolute():
            module_path = (adapter["descriptor"].parent / module_path).resolve()
        case.check(module_path.exists(), "production wasm module exists: %s" % module_path)
        if not module_path.exists():
            return
        info = parse_wasm_module(module_path)
        imports = info["imports"]
        expected_names = {"gkh_host_exec", "gkh_host_handle_len", "gkh_host_handle_read", "gkh_host_handle_drop"}
        case.eq(len(imports), 4, "import count == 4")
        case.check(all(i["kind"] == "func" and i["module"] == "gkh" for i in imports), "all imports are funcs in module 'gkh': %s" % short(imports))
        case.eq({i["name"] for i in imports}, expected_names, "import names exact")
        forbidden_modules = {"wasi_snapshot_preview1", "wasi_unstable", "env"}
        case.check(not any(i["module"] in forbidden_modules for i in imports), "no wasi/env imports")
        exports = info["exports"]
        case.eq(exports.get("memory"), "memory", "exports memory (memory kind)")
        for name in ("alloc", "dealloc", "gkh_manifest", "gkh_init", "gkh_call"):
            case.eq(exports.get(name), "func", "exports %s function" % name)
        case.details["imports"] = imports
        case.details["exports"] = exports
        case.details["module_bytes"] = module_path.stat().st_size

    def case_wasm_forbidden_import(self, case):
        desc = self.fixture_descriptor("forbidden_import")
        wasm_path = FIX_DIR / "forbidden_import" / "guest.wasm"
        case.check(wasm_path.exists(), "forbidden_import fixture guest.wasm exists")
        if wasm_path.exists():
            parsed = parse_wasm_module(wasm_path)
            case.check(any(i["module"] == "wasi_snapshot_preview1" and i["name"] == "fd_write" for i in parsed["imports"]),
                       "fixture guest imports wasi_snapshot_preview1.fd_write: %s" % short(parsed["imports"]))
        policies = ["default", "no_git", "verb_denied", "timeout_short", "tiny_fuel", "small_output"]
        for variant in policies:
            res = self.invoke(case, desc, self.ws["ws_clean"], {"path": "."}, policy_variant=variant,
                              label="forbidden-import[%s]" % variant)
            if not res["raw"]:
                continue
            env = res["raw"]
            case.check(self.expect_error_fields(case, env, "ADAPTER_ERROR", "forbidden-import[%s]" % variant), "forbidden import ADAPTER_ERROR")
            msg = (env.get("error") or {}).get("message", "")
            case.check(("wasi_snapshot_preview1" in msg) or ("fd_write" in msg), "forbidden import message mentions module/name: %r" % short(msg, 200))
            case.eq(env["provenance"]["commands"], [], "forbidden import commands empty")

    def case_wasm_no_wasi_linking(self, case):
        adapter = [a for a in ADAPTERS if a["kind"] == "wasm"][0]
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        patterns = [r"std::fs", r"std::net", r"std::process", r"(?i)wasi"]
        checked = []
        for rel in descriptor.get("source_paths", []):
            p = Path(rel)
            if not p.is_absolute():
                p = (descriptor_path.parent / p).resolve()
            if not p.exists():
                case.check(False, "guest source missing: %s" % p)
                continue
            text = p.read_text(encoding="utf-8", errors="replace")
            if p.suffix == ".rs":
                text = strip_rust_comments(text)
            checked.append(str(p.relative_to(REPO_ROOT)) if str(p).startswith(str(REPO_ROOT)) else p.name)
            for pat in patterns:
                m = re.search(pat, text)
                case.check(m is None, "guest source %s matches banned pattern %s: %r" % (p.name, pat, m.group(0) if m else ""))
        case.details["audited_sources"] = checked
        # host instantiates without WASI linker: forbidden-import fixture must fail ADAPTER_ERROR
        res = self.invoke(case, self.fixture_descriptor("forbidden_import"), self.ws["ws_clean"], {"path": "."}, label="no-wasi-linking")
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "ADAPTER_ERROR", "no-wasi-linking"), "WASI import fails without WASI linker")

    def case_wasm_fuel_exhausted(self, case):
        res = self.invoke(case, self.fixture_descriptor("infinite_loop"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="tiny_fuel", label="fixture infinite_loop tiny_fuel")
        case.check(res["elapsed"] < 2.0, "fuel exhaustion elapsed %.3fs < 2s" % res["elapsed"])
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "LIMIT_EXCEEDED", "fuel-exhausted"), "fuel exhaustion LIMIT_EXCEEDED")
            case.eq(res["raw"]["provenance"]["commands"], [], "fuel exhaustion commands empty")

    def case_wasm_wall_timeout(self, case):
        res = self.invoke(case, self.fixture_descriptor("infinite_loop"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="wasm_timeout", label="fixture infinite_loop wasm_timeout")
        case.check(res["elapsed"] < 3.0, "wasm wall timeout elapsed %.3fs < 3s" % res["elapsed"])
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "TIMEOUT", "wasm-wall-timeout"), "wasm TIMEOUT")
            case.eq(res["raw"]["provenance"]["commands"], [], "wasm timeout commands empty")

    def case_wasm_memory_limit(self, case):
        wasm_path = FIX_DIR / "memory_hog" / "guest.wasm"
        case.check(wasm_path.exists(), "memory_hog guest.wasm exists")
        min_pages = None
        if wasm_path.exists():
            min_pages = parse_wasm_module(wasm_path).get("memory_min_pages")
        if not min_pages:
            min_pages = 18
        limit_bytes = (min_pages + 1) * 65536
        policy_obj = self.policy_obj(self.ws["ws_clean"], "default")
        policy_obj["limits"]["wasm_memory_bytes"] = limit_bytes
        policy_path = self.write_policy("memory-hog-limit", policy_obj)
        res = self.invoke(case, self.fixture_descriptor("memory_hog"), self.ws["ws_clean"], {"path": "."},
                          policy_path=policy_path, label="fixture memory_hog")
        if res["raw"]:
            env = res["raw"]
            case.eq(env.get("ok"), False, "memory limit ok false")
            code = (env.get("error") or {}).get("code")
            case.check(code in ("LIMIT_EXCEEDED", "ADAPTER_ERROR"), "memory limit error code in LIMIT_EXCEEDED/ADAPTER_ERROR (got %r)" % code)
            case.eq(res["rc"], 0, "memory limit CLI exit 0 (no host crash)")
            case.eq(env["provenance"]["commands"], [], "memory limit commands empty")
        case.details["wasm_memory_limit_bytes"] = limit_bytes

    def case_wasm_no_fs_net(self, case):
        adapter = [a for a in ADAPTERS if a["kind"] == "wasm"][0]
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        patterns = [r"std::fs", r"std::net", r"std::process", r"std::env", r"File::", r"TcpStream", r"Command::"]
        checked = []
        for rel in descriptor.get("source_paths", []):
            p = Path(rel)
            if not p.is_absolute():
                p = (descriptor_path.parent / p).resolve()
            if not p.exists():
                case.check(False, "guest source missing: %s" % p)
                continue
            if p.suffix != ".rs":
                continue
            text = strip_rust_comments(p.read_text(encoding="utf-8", errors="replace"))
            checked.append(str(p.relative_to(REPO_ROOT)) if str(p).startswith(str(REPO_ROOT)) else p.name)
            for pat in patterns:
                m = re.search(pat, text)
                case.check(m is None, "guest source %s matches banned pattern %s: %r" % (p.name, pat, m.group(0) if m else ""))
        case.details["audited_sources"] = checked
        case.details["audit"] = "pass"

    # ----- F cases -----

    def audit_python_sidecar(self, case):
        adapter = ADAPTERS[0]
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        banned = [
            r"\bimport\s+(subprocess|socket|urllib|http|ctypes|multiprocessing|pty|resource)\b",
            r"\bfrom\s+(subprocess|socket|urllib|http|ctypes|multiprocessing|pty)\b",
            r"\bos\.(system|popen|exec[lvpe]*|spawn[lvpe]*|fork|open)\b",
            r"\bopen\s*\(",
            r"\bexec\s*\(",
            r"\beval\s*\(",
            r"__import__\s*\(",
            r"\bcompile\s*\(",
            r"\binput\s*\(",
        ]
        allowed_roots = {"sys", "json", "os", "pathlib", "typing", "importlib", "grounded_kernel"}
        all_sources = {}
        combined = []
        for rel in descriptor["source_paths"]:
            p = Path(rel)
            if not p.is_absolute():
                p = (descriptor_path.parent / p).resolve()
            if not case.check(p.exists(), "python source exists: %s" % p):
                continue
            raw = p.read_text(encoding="utf-8", errors="replace")
            stripped = strip_python_comments(raw)
            all_sources[p.name] = len(stripped)
            combined.append(stripped)
            for pat in banned:
                for m in re.finditer(pat, stripped):
                    case.check(False, "python source %s matches banned %r: %r" % (p.name, pat, m.group(0)))
            try:
                tree = ast.parse(stripped)
                for node in ast.walk(tree):
                    if isinstance(node, ast.Import):
                        for alias in node.names:
                            root = alias.name.split(".")[0]
                            case.check(root in allowed_roots, "python source %s disallowed import %s" % (p.name, alias.name))
                    elif isinstance(node, ast.ImportFrom):
                        module = node.module or ""
                        root = module.split(".")[0]
                        case.check(root in allowed_roots, "python source %s disallowed from-import %s" % (p.name, module))
            except SyntaxError as exc:
                case.check(False, "python source %s AST parse failed: %s" % (p.name, exc))
        joined = "\n".join(combined)
        imported = bool(re.search(r"from\s+grounded_kernel\.plugins\s+import\s+gitops|import\s+grounded_kernel\.plugins\.gitops", joined))
        called = bool(re.search(r"gitops\.git_status\b|\bgit_status\s*\(", joined))
        case.check(imported, "python adapter imports gitops plugin (control reuse)")
        case.check(called, "python adapter calls gitops.git_status")
        case.details.update({
            "audited_sources": checklist(all_sources),
            "banned_patterns": banned,
            "gitops_reuse": {"imported": imported, "called": called},
            "audit": "pass" if not case.failures else "fail",
        })
        return not case.failures

    def audit_node_sidecar(self, case):
        adapter = ADAPTERS[1]
        descriptor_path = adapter["descriptor"]
        descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
        banned = [
            r"child_process", r"node:child_process", r"node:fs", r"from\s+['\"]fs", r"require\s*\(\s*['\"]fs",
            r"node:net", r"node:http", r"node:https", r"node:dgram", r"node:tls",
            r"node:worker_threads", r"node:vm", r"\bfetch\s*\(", r"Deno\.", r"Bun\.",
            r"process\.dlopen", r"process\.binding", r"eval\s*\(", r"new\s+Function",
            r"WebAssembly\.(instantiate|compile)", r"import\s*\(",
            r"\b(spawn|exec|execFile|fork)\s*\(",
        ]
        all_sources = {}
        combined = []
        for rel in descriptor["source_paths"]:
            p = Path(rel)
            if not p.is_absolute():
                p = (descriptor_path.parent / p).resolve()
            if not case.check(p.exists(), "node source exists: %s" % p):
                continue
            raw = p.read_text(encoding="utf-8", errors="replace")
            stripped = strip_js_comments(raw)
            all_sources[p.name] = len(stripped)
            combined.append(stripped)
            for pat in banned:
                for m in re.finditer(pat, stripped):
                    case.check(False, "node source %s matches banned %r: %r" % (p.name, pat, m.group(0)))
            specifiers = []
            for pat in [
                r"""(?:^|[;\n])\s*import\s+(?:[^'";]*?\s+from\s+)?['"]([^'"]+)['"]""",
                r"""(?:^|[;\n])\s*export\s+[^'";]*?\s+from\s+['"]([^'"]+)['"]""",
                r"""require\s*\(\s*['"]([^'"]+)['"]\s*\)""",
                r"""import\s*\(\s*['"]([^'"]+)['"]\s*\)""",
            ]:
                specifiers.extend(re.findall(pat, stripped))
            for spec in specifiers:
                case.check(spec == "node:readline", "node source %s import specifier allowed (got %r)" % (p.name, spec))
        joined = "\n".join(combined)
        code_only = strip_js_strings(joined)
        case.check(not re.search(r"\b(spawn|exec|execFile|fork)\b(?!\s*:)", code_only), "node source has no process-spawn identifiers (strings excluded)")
        extra_net = [r"\bWebSocket\b", r"\bXMLHttpRequest\b", r"\bEventSource\b", r"navigator\.sendBeacon"]
        for pat in extra_net:
            m = re.search(pat, code_only)
            case.check(m is None, "node source has no network API %s" % pat)
        case.details.update({
            "audited_sources": checklist(all_sources),
            "banned_patterns": banned,
            "audit": "pass" if not case.failures else "fail",
        })
        return not case.failures

    def case_audit_python(self, case):
        self.audit_python = self.audit_python_sidecar(case)

    def case_audit_node(self, case):
        self.audit_node = self.audit_node_sidecar(case)

    # ----- G cases -----

    def case_lifecycle(self, case):
        self.require_host_tests(case, [r"lifecycle", r"initialize.*health", r"health.*initialize", r"shutdown", r"before.*init"], "lifecycle-initialize-health")
        for adapter in ADAPTERS:
            if adapter["kind"] == "sidecar":
                self.probe_sidecar_lifecycle(case, adapter)
            else:
                ws = self.ws["ws_clean"]
                policy = self.policy_obj(ws, "default")
                init_params = {
                    "protocol_version": PROTOCOL_VERSION,
                    "workspace": str(ws),
                    "permissions": policy["permissions"],
                    "limits": policy["limits"],
                }
                init_result = self.probe_wasm_init(adapter, init_params)
                case.eq(init_result.get("ok"), True, "wasm gkh_init ok")
                case.eq(init_result.get("protocol_version"), PROTOCOL_VERSION, "wasm gkh_init protocol_version")
                case.eq(init_result.get("adapter_id"), adapter["id"], "wasm gkh_init adapter_id")
                # Host owns health/shutdown synthesis for WASM; CLI invoke proves
                # host instantiate+gkh_init+invoke+drop lifecycle end to end.
                res = self.invoke(case, adapter, ws, {"path": "."}, label="lifecycle-cli[%s]" % adapter["id"], adapter_meta=adapter)
                if res["raw"]:
                    case.eq(res["raw"].get("ok"), True, "wasm lifecycle invoke ok")

    def case_sidecar_id_collision(self, case):
        out = self.invoke(case, self.fixture_descriptor("id_collision"), self.ws["ws_fixture"], {"path": "."},
                          label="id-collision callback-int")
        case.check(out["elapsed"] < 2.0, "id collision callback elapsed %.3fs < 2s" % out["elapsed"])
        if out["raw"]:
            case.check(self.expect_error_fields(case, out["raw"], "PROTOCOL_ERROR", "id-collision-callback"), "callback integer id PROTOCOL_ERROR")
            case.eq(out["raw"]["provenance"]["commands"], [], "id collision commands empty")
        out2 = self.invoke(case, self.fixture_descriptor("id_collision"), self.ws["ws_fixture"], {"path": "response"},
                           label="id-collision response-string")
        case.check(out2["elapsed"] < 2.0, "id collision response elapsed %.3fs < 2s" % out2["elapsed"])
        if out2["raw"]:
            case.check(self.expect_error_fields(case, out2["raw"], "PROTOCOL_ERROR", "id-collision-response"), "string response id PROTOCOL_ERROR")
            case.eq(out2["raw"]["provenance"]["commands"], [], "id collision response commands empty")

    def case_sidecar_stdout_purity(self, case):
        res = self.invoke(case, self.fixture_descriptor("stdout_noise"), self.ws["ws_clean"], {"path": "."}, label="fixture stdout_noise")
        case.check(res["elapsed"] < 2.0, "stdout noise elapsed %.3fs < 2s" % res["elapsed"])
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "PROTOCOL_ERROR", "stdout-noise"), "stdout noise PROTOCOL_ERROR")
            case.eq(res["raw"]["provenance"]["commands"], [], "stdout noise commands empty")

    def case_sidecar_invoke_timeout(self, case):
        pidfile = self.tmp_root / "slow_sidecar.pid"
        if pidfile.exists():
            pidfile.unlink()
        res = self.invoke(case, self.fixture_descriptor("slow_sidecar"), self.ws["ws_clean"], {"path": "."},
                          policy_variant="timeout_short", env_extra={"GKH_FIXTURE_PIDFILE": str(pidfile)},
                          label="fixture slow_sidecar timeout_short")
        case.check(res["elapsed"] < 2.0, "slow sidecar timeout elapsed %.3fs < 2s" % res["elapsed"])
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "TIMEOUT", "slow-sidecar"), "slow sidecar TIMEOUT")
            case.eq(res["raw"]["provenance"]["commands"], [], "slow sidecar commands empty")
        pid = None
        if case.check(pidfile.exists(), "slow_sidecar pidfile written"):
            try:
                pid = int(pidfile.read_text(encoding="utf-8").strip().splitlines()[0])
            except Exception as exc:  # noqa: BLE001
                case.check(False, "cannot parse pidfile: %s" % exc)
        if pid is not None:
            alive = True
            deadline = time.monotonic() + 0.5
            while time.monotonic() < deadline:
                try:
                    os.kill(pid, 0)
                    alive = True
                    time.sleep(0.02)
                except ProcessLookupError:
                    alive = False
                    break
                except PermissionError:
                    alive = True
                    break
            if alive:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
            case.check(not alive, "slow sidecar pid %d no longer alive after CLI returns" % pid)

    def case_sidecar_exit_mid_invoke(self, case):
        res = self.invoke(case, self.fixture_descriptor("exit_mid_invoke"), self.ws["ws_clean"], {"path": "."}, label="fixture exit_mid_invoke")
        case.check(res["elapsed"] < 2.0, "exit mid invoke elapsed %.3fs < 2s" % res["elapsed"])
        if res["raw"]:
            case.check(self.expect_error_fields(case, res["raw"], "PROTOCOL_ERROR", "exit-mid-invoke"), "exit mid invoke PROTOCOL_ERROR")
            case.eq(res["raw"]["provenance"]["commands"], [], "exit mid invoke commands empty")

    def case_cli_timeout_envelope(self, case):
        for adapter in ADAPTERS:
            res = self.invoke(case, adapter, self.ws["ws_clean"], {"path": "."}, policy_variant="timeout_short",
                              label="timeout-short-prod[%s]" % adapter["id"], adapter_meta=adapter,
                              expect_payload={"available": True, "path": "<WS>", "status": "## main\n"})
            if res["raw"]:
                case.eq(res["raw"].get("ok"), True, "%s ok under timeout_short" % adapter["id"])
                case.adapter_note(adapter["id"], {"elapsed_ms": round(res["elapsed"] * 1000, 3), "ok": res["raw"].get("ok")})

    def case_cli_exit_codes(self, case):
        desc = ADAPTERS[0]["descriptor"]
        policy = self.ensure_policy(self.ws["ws_clean"], "default")
        cmds = [
            ("unknown-subcommand", [str(HOST_BIN), "bogus"]),
            ("invalid-flag", [str(HOST_BIN), "invoke", "--adapter", str(desc), "--policy", str(policy), "--verb", "git_status", "--args", "{}", "--bogus"]),
            ("missing-policy", [str(HOST_BIN), "invoke", "--adapter", str(desc), "--verb", "git_status", "--args", "{}"]),
            ("unreadable-policy", [str(HOST_BIN), "invoke", "--adapter", str(desc), "--policy", str(self.tmp_root / "no-such-policy.json"), "--verb", "git_status", "--args", "{}"]),
            ("unreadable-adapter", [str(HOST_BIN), "invoke", "--adapter", str(self.tmp_root / "no-such-descriptor.json"), "--policy", str(policy), "--verb", "git_status", "--args", "{}"]),
        ]
        for name, argv in cmds:
            rc, out, err, elapsed = self.run_cmd(argv, cwd=REPO_ROOT, env=self.base_env(), timeout=30)
            case.eq(rc, 2, "%s exit 2" % name)
            case.eq(out, "", "%s stdout empty" % name)
            case.check(len(err.strip()) > 0, "%s stderr non-empty" % name)

    def bench_raw(self, adapter, ws, args, iterations, policy_variant="default", policy_path=None, budget=None, env_extra=None):
        if policy_path is None:
            policy_path = self.ensure_policy(ws, policy_variant)
        if isinstance(args, str):
            args_text = args
        else:
            args_text = json.dumps(args, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
        argv = [
            str(HOST_BIN), "bench",
            "--adapter", str(adapter["descriptor"] if isinstance(adapter, dict) else adapter),
            "--policy", str(policy_path),
            "--verb", "git_status",
            "--args", args_text,
            "--iterations", str(iterations),
        ]
        if budget is not None:
            argv.extend(["--budget", str(budget)])
        return self.run_cmd(argv, cwd=REPO_ROOT, env=self.base_env(env_extra), timeout=60)

    def case_bench_shape(self, case):
        for adapter in ADAPTERS:
            rc, out, err, elapsed = self.bench_raw(adapter, self.ws["ws_clean"], {"path": "."}, 5)
            parsed = self.parse_one_line_json(case, rc, out, err, "bench-shape[%s]" % adapter["id"], check_canonical=False)
            if not parsed:
                continue
            case.eq(parsed.get("protocol_version"), PROTOCOL_VERSION, "%s protocol_version" % adapter["id"])
            case.eq(parsed.get("adapter_id"), adapter["id"], "%s adapter_id" % adapter["id"])
            case.eq(parsed.get("verb"), "git_status", "%s verb" % adapter["id"])
            case.eq(parsed.get("iterations"), 5, "%s iterations" % adapter["id"])
            case.check(isinstance(parsed.get("manifest_ms"), (int, float)) and parsed.get("manifest_ms") > 0, "%s manifest_ms > 0" % adapter["id"])
            case.check(isinstance(parsed.get("init_ms"), (int, float)) and parsed.get("init_ms") >= 0, "%s init_ms >= 0" % adapter["id"])
            case.check(isinstance(parsed.get("shutdown_ms"), (int, float)) and parsed.get("shutdown_ms") >= 0, "%s shutdown_ms >= 0" % adapter["id"])
            inv = parsed.get("invoke_ms")
            runs = parsed.get("runs")
            case.check(isinstance(inv, list) and len(inv) == 5 and all(isinstance(x, (int, float)) and x >= 0 for x in inv), "%s invoke_ms list len5 >=0" % adapter["id"])
            case.check(isinstance(runs, list) and len(runs) == 5, "%s runs list len5" % adapter["id"])
            for i, run in enumerate(runs if isinstance(runs, list) else []):
                if case.check(isinstance(run, dict), "%s runs[%d] object" % (adapter["id"], i)):
                    case.check(isinstance(run.get("invoke_ms"), (int, float)) and run.get("invoke_ms") >= 0, "%s runs[%d].invoke_ms" % (adapter["id"], i))
                    case.eq(run.get("ok"), True, "%s runs[%d].ok" % (adapter["id"], i))
                    case.eq(run.get("truncated"), False, "%s runs[%d].truncated" % (adapter["id"], i))
                    case.eq(run.get("error_code"), None, "%s runs[%d].error_code" % (adapter["id"], i))
                    if isinstance(inv, list) and i < len(inv) and isinstance(run.get("invoke_ms"), (int, float)):
                        case.check(abs(run["invoke_ms"] - inv[i]) <= 0.01, "%s runs[%d].invoke_ms matches invoke_ms" % (adapter["id"], i))
            case.eq(parsed.get("ok_count"), 5, "%s ok_count" % adapter["id"])
            case.eq(parsed.get("error_count"), 0, "%s error_count" % adapter["id"])
            summary = parsed.get("summary") or {}
            case.eq(set(summary.keys()), {"min_ms", "max_ms", "mean_ms", "median_ms", "p95_ms", "total_ms"}, "%s summary keys" % adapter["id"])
            if isinstance(inv, list) and len(inv) == 5 and all(isinstance(x, (int, float)) for x in inv):
                s = sorted(inv)
                exp = {
                    "min_ms": min(inv),
                    "max_ms": max(inv),
                    "mean_ms": sum(inv) / len(inv),
                    "median_ms": statistics.median(inv),
                    "p95_ms": s[math.ceil(0.95 * len(s)) - 1],
                    "total_ms": sum(inv),
                }
                for k, v in exp.items():
                    actual = summary.get(k)
                    case.check(isinstance(actual, (int, float)) and abs(float(actual) - float(v)) <= 0.01,
                               "%s summary.%s %.6f vs computed %.6f" % (adapter["id"], k, float(actual) if isinstance(actual, (int, float)) else float("nan"), v))
            case.adapter_note(adapter["id"], {
                "iterations": parsed.get("iterations"),
                "manifest_ms": parsed.get("manifest_ms"),
                "init_ms": parsed.get("init_ms"),
                "mean_ms": summary.get("mean_ms"),
                "p95_ms": summary.get("p95_ms"),
            })

    def case_bench_persistent_reuse(self, case):
        self.require_host_tests(case, [r"cli_bench_shape_persistence_and_stats", r"bench.*reuse", r"persist", r"spawn.*once"], "bench-persistent-reuse")
        logfile = self.tmp_root / "count_calls_reuse.log"
        if logfile.exists():
            logfile.unlink()
        rc, out, err, elapsed = self.bench_raw(self.fixture_descriptor("count_calls"), self.ws["ws_clean"], {"path": "."}, 3,
                                               env_extra={"GKH_FIXTURE_CALL_LOG": str(logfile)})
        parsed = self.parse_one_line_json(case, rc, out, err, "bench-reuse-fixture", check_canonical=False)
        if parsed:
            case.eq(parsed.get("iterations"), 3, "reuse fixture iterations")
            case.eq(parsed.get("ok_count"), 3, "reuse fixture ok_count")
        logs = logfile.read_text(encoding="utf-8").splitlines() if logfile.exists() else []
        case.eq(logs.count("SPAWN"), 1, "bench spawned sidecar once (log=%s)" % short(logs, 300))
        case.eq(logs.count("METHOD manifest"), 1, "bench called manifest once (log=%s)" % short(logs, 300))
        case.eq(logs.count("METHOD initialize"), 1, "bench called initialize once (log=%s)" % short(logs, 300))
        case.eq(logs.count("METHOD invoke"), 3, "bench invoked 3 times (log=%s)" % short(logs, 300))
        # WASM instance reuse: fixture instance_counter succeeds on first
        # gkh_call and returns ADAPTER_ERROR on the same instance's second call.
        # Reuse across bench iterations therefore yields ok_count=1, error_count=1.
        rc_w, out_w, err_w, elapsed_w = self.bench_raw(self.fixture_descriptor("instance_counter"), self.ws["ws_clean"], {"path": "."}, 2)
        parsed_w = self.parse_one_line_json(case, rc_w, out_w, err_w, "bench-reuse-wasm-fixture", check_canonical=False)
        if parsed_w:
            case.eq(parsed_w.get("iterations"), 2, "instance_counter iterations")
            case.eq(parsed_w.get("ok_count"), 1, "WASM instance reused across bench iterations (first call ok)")
            case.eq(parsed_w.get("error_count"), 1, "WASM instance reused across bench iterations (second call same instance errored)")
            runs_w = parsed_w.get("runs") or []
            if len(runs_w) == 2:
                case.eq(runs_w[0].get("ok"), True, "instance_counter run0 ok")
                case.eq(runs_w[1].get("ok"), False, "instance_counter run1 not ok (same instance counter)")
                case.eq(runs_w[1].get("error_code"), "ADAPTER_ERROR", "instance_counter run1 error_code")
        # iterations bounds exit 2
        for n in (0, 10001):
            rc2, out2, err2, elapsed2 = self.bench_raw(ADAPTERS[0]["descriptor"], self.ws["ws_clean"], {"path": "."}, n)
            case.eq(rc2, 2, "bench iterations %d exit 2" % n)
            case.eq(out2, "", "bench iterations %d stdout empty" % n)
            case.check(len(err2.strip()) > 0, "bench iterations %d stderr non-empty" % n)

    def case_bench_per_iteration(self, case):
        self.require_host_tests(case, [r"cli_bench_shape_persistence_and_stats", r"per_iteration", r"per-iteration", r"bench.*envelope", r"initialize.*once"], "bench-per-iteration-envelope")
        logfile = self.tmp_root / "count_calls_per_iteration.log"
        if logfile.exists():
            logfile.unlink()
        rc, out, err, elapsed = self.bench_raw(self.fixture_descriptor("count_calls"), self.ws["ws_clean"], {"path": "."}, 2,
                                               env_extra={"GKH_FIXTURE_CALL_LOG": str(logfile)})
        parsed = self.parse_one_line_json(case, rc, out, err, "bench-per-iteration-fixture", check_canonical=False)
        if parsed:
            case.eq(parsed.get("iterations"), 2, "per-iteration fixture iterations")
            case.eq(parsed.get("ok_count"), 2, "per-iteration fixture ok_count")
        logs = logfile.read_text(encoding="utf-8").splitlines() if logfile.exists() else []
        case.eq(logs.count("METHOD manifest"), 1, "bench manifest once for 2 iterations (log=%s)" % short(logs, 300))
        case.eq(logs.count("METHOD initialize"), 1, "bench initialize once for 2 iterations (log=%s)" % short(logs, 300))
        case.eq(logs.count("METHOD invoke"), 2, "bench invoke twice (log=%s)" % short(logs, 300))

    def case_cancel_notification(self, case):
        matched = self.require_host_tests(case, [r"cancel"], "cancel-notification", require=False)
        if not matched:
            case.skip("CASES.md marks cancel-notification optional for G1; host CLI never sends cancel (PROTOCOL.md §6)")

    # ----- H cases -----

    def case_host_build(self, case):
        hb = self.host_build or {}
        case.eq(hb.get("rc"), 0, "cargo build --offline exit 0")
        if hb.get("rc") != 0:
            case.failures.append("host build stderr: %s" % short(hb.get("stderr", ""), 500))
        case.check(HOST_BIN.exists(), "host binary exists at target/debug/gkh-adapter-host")
        if HOST_BIN.exists():
            case.check(os.access(str(HOST_BIN), os.X_OK), "host binary executable")
        toml_path = HOST_DIR / "Cargo.toml"
        lock_path = HOST_DIR / "Cargo.lock"
        if case.check(toml_path.exists(), "host Cargo.toml exists"):
            toml = toml_path.read_text(encoding="utf-8")
            pinned = re.search(r'\bwasmtime\s*=\s*\{[^}]*"=27\.0\.0"', toml, re.S) or re.search(r'\bwasmtime\s*=\s*"=27\.0\.0"', toml)
            case.check(bool(pinned), 'Cargo.toml pins wasmtime = "=27.0.0"')
        if case.check(lock_path.exists(), "host Cargo.lock exists"):
            lock = lock_path.read_text(encoding="utf-8")
            found_versions = []
            for block in lock.split("[[package]]"):
                if re.search(r'name\s*=\s*"wasmtime"', block):
                    m = re.search(r'version\s*=\s*"([^"]+)"', block)
                    if m:
                        found_versions.append(m.group(1))
            case.check(found_versions == ["27.0.0"], "Cargo.lock wasmtime version pinned to 27.0.0 (got %s)" % found_versions)
        case.details["build_elapsed_s"] = round(hb.get("elapsed", 0.0), 3)

    def case_guest_build(self, case):
        gb = self.guest_build or {}
        case.eq(gb.get("rc"), 0, "cargo build --release --target wasm32-unknown-unknown --offline exit 0")
        if gb.get("rc") != 0:
            case.failures.append("guest build stderr: %s" % short(gb.get("stderr", ""), 500))
        case.check(RUST_GUEST_TARGET.exists(), "gkh_gitops.wasm produced at expected target path")
        if RUST_GUEST_TARGET.exists():
            case.check(RUST_GUEST_TARGET.stat().st_size > 0, "gkh_gitops.wasm nonempty")
        descriptor_path = [a for a in ADAPTERS if a["kind"] == "wasm"][0]["descriptor"]
        if descriptor_path.exists():
            d = json.loads(descriptor_path.read_text(encoding="utf-8"))
            mod = Path(d.get("module", ""))
            resolved = mod if mod.is_absolute() else (descriptor_path.parent / mod).resolve()
            case.check(resolved.exists(), "rust descriptor module resolves to built wasm: %s" % resolved)
        case.details["build_elapsed_s"] = round(gb.get("elapsed", 0.0), 3)
        case.details["fixture_wasm_builds"] = {
            n: {"rc": i.get("rc"), "copied": i.get("copied")} for n, i in self.fixture_builds.items()
        }
        for name, info in self.fixture_builds.items():
            case.eq(info.get("rc"), 0, "fixture %s cargo build exit 0" % name)
            case.check(info.get("copied"), "fixture %s guest.wasm produced" % name)

    def case_no_shell_git(self, case):
        src_dir = HOST_DIR / "src"
        patterns = [
            r"\bsh\s+-c\b",
            r"\bbash\s+-c\b",
            r'Command::new\s*\(\s*"(?:sh|bash)"\s*\)',
            r'Command::new\s*\(\s*"/bin/(?:sh|bash)"\s*\)',
        ]
        files = sorted(src_dir.glob("*.rs")) if src_dir.exists() else []
        case.check(len(files) > 0, "host src/*.rs files exist")
        matches = []
        for p in files:
            stripped = strip_rust_comments(p.read_text(encoding="utf-8", errors="replace"))
            for pat in patterns:
                for m in re.finditer(pat, stripped):
                    matches.append({"file": p.name, "pattern": pat, "match": m.group(0)})
        case.eq(matches, [], "host source has no shell invocation patterns")
        # sidecar adapters never execute git directly: rely on F audit results
        case.eq(self.audit_python, True, "python sidecar source audit passed (no direct exec)")
        case.eq(self.audit_node, True, "node sidecar source audit passed (no direct exec)")
        case.details["host_sources"] = [p.name for p in files]
        case.details["shell_patterns"] = patterns

    def case_submodule_clean(self, case):
        self.submodule_after = self.capture_submodule()
        case.eq(self.submodule_before, "", "grounded-kernel clean before conformance run")
        case.eq(self.submodule_after, "", "grounded-kernel clean after conformance run")
        case.details["before"] = self.submodule_before
        case.details["after"] = self.submodule_after

    # ----- main run / report -----

    def run(self):
        self.build_all()
        self.setup_fixtures()
        if self.host_build and self.host_build.get("rc") == 0 and HOST_BIN.exists():
            self.build_cases()
        else:
            # Record all normative cases as failed honestly with prerequisite reason.
            reason = "prerequisite failed: host build did not produce binary (rc=%s): %s" % (
                (self.host_build or {}).get("rc"), short((self.host_build or {}).get("stderr", ""), 400))
            for sid in [
                "manifest-parity", "discover-full", "discover-task-match", "discover-task-keyword", "discover-task-nomatch",
                "discover-bad-descriptor", "discover-bad-policy", "version",
            ]:
                c = Case(sid, "A", "prerequisite blocked")
                c.check(False, reason)
                self.cases.append(c.finalize())
            c = Case("host-build-offline", "H", "host offline build")
            c.eq((self.host_build or {}).get("rc"), 0, "cargo build --offline exit 0")
            c.failures.append(reason)
            self.cases.append(c.finalize())
        return self.make_report()

    def make_report(self):
        passed = sum(1 for c in self.cases if c["status"] == "passed")
        failed = sum(1 for c in self.cases if c["status"] == "failed")
        skipped = sum(1 for c in self.cases if c["status"] == "skipped")
        host_tests = None
        if self.host_tests is not None:
            host_tests = {
                "rc": self.host_tests["rc"],
                "elapsed_s": round(self.host_tests["elapsed"], 3),
                "suite_results": self.host_tests["suite_results"],
                "tests": self.host_tests["tests"],
                "stdout_tail": self.host_tests["stdout"][-4000:],
                "stderr_tail": self.host_tests["stderr"][-2000:],
            }
        return {
            "report_schema": "gkh-phase1-conformance-report/1.0",
            "generated_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f+00:00"),
            "runner": {
                "python": sys.version.split()[0],
                "platform": platform.platform(),
            },
            "summary": {
                "total": len(self.cases),
                "passed": passed,
                "failed": failed,
                "skipped": skipped,
                "exit_code": 0 if failed == 0 else 1,
            },
            "host_unit_tests": host_tests,
            "cases": self.cases,
        }

    def write_reports(self, report):
        self.report_path.parent.mkdir(parents=True, exist_ok=True)
        self.report_path.write_text(json.dumps(report, sort_keys=True, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
        lines = []
        s = report["summary"]
        lines.append("GKH Phase 1 conformance run")
        lines.append("generated_at: %s" % report["generated_at"])
        lines.append("summary: total=%d passed=%d failed=%d skipped=%d exit=%d" % (s["total"], s["passed"], s["failed"], s["skipped"], s["exit_code"]))
        if report.get("host_unit_tests"):
            ht = report["host_unit_tests"]
            lines.append("host cargo test: rc=%s elapsed=%.3fs tests=%d" % (ht.get("rc"), ht.get("elapsed_s", 0.0), len(ht.get("tests") or {})))
            for sr in ht.get("suite_results") or []:
                lines.append("  " + sr)
        lines.append("")
        for c in report["cases"]:
            lines.append("[%s] %s (%s) assertions=%d - %s" % (c["status"].upper(), c["id"], c["section"], c["assertions"], c["description"]))
            for f in c["failures"]:
                for fl in f.splitlines():
                    lines.append("    FAIL: " + fl)
        self.txt_path.parent.mkdir(parents=True, exist_ok=True)
        self.txt_path.write_text("\n".join(lines) + "\n", encoding="utf-8")

    def cleanup(self):
        shutil.rmtree(str(self.tmp_root), ignore_errors=True)


def checklist(sources):
    return [{"file": k, "stripped_chars": v} for k, v in sorted(sources.items())]


def main(argv=None):
    parser = argparse.ArgumentParser(description="Phase 1 GKH adapter conformance runner")
    parser.add_argument("--report", default=str(CONF_DIR / "last_run.json"), help="machine-readable JSON report path")
    parser.add_argument("--txt-report", default=None, help="human-readable report path (default: sibling .txt of --report)")
    args = parser.parse_args(argv)
    report_path = Path(args.report)
    if not report_path.is_absolute():
        report_path = (Path.cwd() / report_path).resolve()
    txt_path = Path(args.txt_report) if args.txt_report else report_path.with_suffix(".txt")
    if not txt_path.is_absolute():
        txt_path = (Path.cwd() / txt_path).resolve()
    runner = Runner(report_path, txt_path)
    report = None
    try:
        report = runner.run()
    finally:
        runner.cleanup()
    if report is not None:
        runner.write_reports(report)
        s = report["summary"]
        print("conformance: total=%d passed=%d failed=%d skipped=%d" % (s["total"], s["passed"], s["failed"], s["skipped"]))
        for c in report["cases"]:
            if c["status"] == "failed":
                print("FAIL %s: %s" % (c["id"], c["failures"][0] if c["failures"] else "unknown"))
        print("report: %s" % report_path)
        print("text: %s" % txt_path)
        return 0 if s["failed"] == 0 else 1
    return 1


if __name__ == "__main__":
    sys.exit(main())
