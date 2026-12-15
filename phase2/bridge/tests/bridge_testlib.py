"""Real subprocess host driver and fixtures for plugin_host.py tests.

This is TEST HOST code.  It spawns the real sidecar, speaks the NDJSON
JSON-RPC protocol, and plays the role of the Rust core for ``host.exec``:
it executes the command itself with the real host ``git``/``bash`` in an
isolated temp workspace, enforces the default bridge policy, and builds
sealed CommandReceipt dicts.  Production plugin logic is never mocked: the
sidecar imports the real modules from ``grounded-kernel/src``.
"""

from __future__ import annotations

import hashlib
import json
import os
import select
import signal
import subprocess
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
VENV_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
ORACLE_SRC = REPO_ROOT / "grounded-kernel" / "src"
PLUGIN_HOST = REPO_ROOT / "phase2" / "bridge" / "plugin_host.py"

SCRUB_PREFIXES = ("GKH_", "GIT_", "PYTHON", "ATHENEUM", "MAGALLAN")
SCRUB_EXACT = {"VIRTUAL_ENV", "CONDA_PREFIX", "OLDPWD"}


def scrubbed_environ(base=None) -> dict:
    env = dict(os.environ if base is None else base)
    for key in list(env):
        if key.startswith(SCRUB_PREFIXES) or key in SCRUB_EXACT:
            del env[key]
    return env


def _as_text(value) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return str(value)


def seal_receipt(receipt: dict) -> dict:
    body = {
        "argv": list(receipt["argv"]),
        "cwd": receipt["cwd"],
        "returncode": receipt["returncode"],
        "stdout": receipt["stdout"],
        "stderr": receipt["stderr"],
        "started_at": receipt["started_at"],
        "duration_ms": receipt["duration_ms"],
        "timed_out": receipt["timed_out"],
        "stdin": receipt["stdin"],
        "sha256": "",
        "prev_sha256": receipt["prev_sha256"],
    }
    canonical = json.dumps(
        body, sort_keys=True, separators=(",", ":"), ensure_ascii=True
    )
    sealed = dict(receipt)
    sealed["sha256"] = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
    return sealed


def verify_receipt_seal(receipt: dict) -> bool:
    if not isinstance(receipt, dict):
        return False
    if not receipt.get("sha256"):
        return not receipt.get("prev_sha256")
    recomputed = seal_receipt(receipt)
    return recomputed["sha256"] == receipt["sha256"]


class TempSession:
    """Isolated <TMP>/{ws,home,tmp,bin} matching PARITY_CONTRACT §3."""

    def __init__(self, prefix="gkh-bridge-test-"):
        raw = tempfile.mkdtemp(prefix=prefix)
        self.root = Path(raw).resolve()
        self.ws = self.root / "ws"
        self.home = self.root / "home"
        self.tmp = self.root / "tmp"
        self.bin = self.root / "bin"
        for directory in (self.ws, self.home, self.tmp, self.bin):
            directory.mkdir(parents=True, exist_ok=True)
        self.session_id = "ws-session"
        self.project = "ws"
        self.session_env = self._build_session_env()
        self.sidecar_env = dict(self.session_env)
        self.sidecar_env["PYTHONPATH"] = str(ORACLE_SRC)
        self.sidecar_env["PYTHONDONTWRITEBYTECODE"] = "1"
        self.sidecar_env["PYTHONHASHSEED"] = "0"
        self.git_head_value = None

    def _build_session_env(self) -> dict:
        env = scrubbed_environ()
        inherited_path = env.get("PATH", "/usr/bin:/bin")
        env.update(
            {
                "HOME": str(self.home),
                "TMPDIR": str(self.tmp),
                "PATH": f"{self.bin}:{inherited_path}",
                "GIT_CEILING_DIRECTORIES": str(self.root),
                "GIT_CONFIG_NOSYSTEM": "1",
                "LC_ALL": "C",
                "LANG": "C",
                "TZ": "UTC",
                "COLUMNS": "80",
                "GKH_SESSION_ID": self.session_id,
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONHASHSEED": "0",
            }
        )
        return env

    def session(self, git_head=None) -> dict:
        return {
            "workspace": str(self.ws),
            "atheneum_db": str(self.root / "missing_atheneum.db"),
            "git_head": git_head if git_head is not None else self.git_head_value,
            "session_id": self.session_id,
            "project": self.project,
        }

    def run(self, argv, cwd=None, env=None, timeout=15):
        merged = dict(self.session_env)
        if env:
            merged.update(env)
        return subprocess.run(
            argv,
            cwd=str(cwd or self.ws),
            env=merged,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=timeout,
        )

    def write_file(self, relpath: str, content: str, cwd=None) -> Path:
        target = Path(cwd or self.ws) / relpath
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
        return target

    def init_git_repo(self, branch="main", commit_message="initial commit"):
        git_env = {
            "GIT_AUTHOR_NAME": "Test User",
            "GIT_AUTHOR_EMAIL": "test@example.com",
            "GIT_COMMITTER_NAME": "Test User",
            "GIT_COMMITTER_EMAIL": "test@example.com",
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00",
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00",
        }
        result = self.run(["git", "init", "-b", branch], env=git_env)
        if result.returncode != 0:
            result = self.run(["git", "init"], env=git_env)
            if result.returncode == 0:
                result = self.run(["git", "checkout", "-b", branch], env=git_env)
        if result.returncode != 0:
            raise RuntimeError(f"git init failed: {result.stderr}")
        self.git_env = git_env
        add = self.run(["git", "add", "-A"], env=git_env)
        if add.returncode != 0:
            raise RuntimeError(f"git add failed: {add.stderr}")
        commit = self.run(["git", "commit", "-m", commit_message], env=git_env)
        if commit.returncode != 0:
            raise RuntimeError(f"git commit failed: {commit.stderr}")
        self.git_head_value = self.git_head()

    def git_commit(self, message):
        add = self.run(["git", "add", "-A"], env=self.git_env)
        if add.returncode != 0:
            raise RuntimeError(f"git add failed: {add.stderr}")
        commit = self.run(["git", "commit", "-m", message], env=self.git_env)
        if commit.returncode != 0:
            raise RuntimeError(f"git commit failed: {commit.stderr}")
        self.git_head_value = self.git_head()

    def git_head(self):
        res = self.run(["git", "rev-parse", "HEAD"])
        if res.returncode != 0:
            return None
        return res.stdout.strip()

    def cleanup(self):
        import shutil

        shutil.rmtree(self.root, ignore_errors=True)


class ProtocolViolation(AssertionError):
    pass


class Sidecar:
    """Host-side driver for one real plugin_host.py process."""

    def __init__(
        self,
        temp: TempSession,
        session: dict = None,
        *,
        allowed_exec=("git", "bash"),
        default_timeout=60,
        max_timeout=900,
        allow_env_override=False,
        stderr_capture=True,
    ):
        self.temp = temp
        self.session = session or temp.session()
        self.workspace = Path(self.session["workspace"]).resolve()
        self.command_env = dict(temp.session_env)
        self.allowed_exec = set(allowed_exec)
        self.default_timeout = default_timeout
        self.max_timeout = max_timeout
        self.allow_env_override = allow_env_override
        self.request_seq = 0
        self.issued_by_invoke = {}
        self.forced_exec_error = None
        self.exec_requests = []
        self.raw_stdout_frames = []
        self.raw_stdin_frames = []
        self.stderr_lines = []
        self._buf = b""
        self._eof = False
        self.proc = subprocess.Popen(
            [str(VENV_PYTHON), "-u", str(PLUGIN_HOST)],
            cwd=str(self.workspace),
            env=temp.sidecar_env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        self._stderr_thread = None
        if stderr_capture:
            self._stderr_thread = threading.Thread(
                target=self._drain_stderr, daemon=True
            )
            self._stderr_thread.start()

    def _drain_stderr(self):
        try:
            for line in iter(self.proc.stderr.readline, b""):
                self.stderr_lines.append(
                    line.decode("utf-8", errors="replace").rstrip("\n")
                )
        except Exception:
            pass

    # -- raw wire ---------------------------------------------------------

    def write_obj(self, obj: dict):
        line = json.dumps(obj, ensure_ascii=True, separators=(",", ":"))
        self.raw_stdin_frames.append(line.encode("ascii"))
        self.write_raw(line + "\n")

    def write_raw(self, data):
        if isinstance(data, str):
            data = data.encode("utf-8")
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def _read_raw_line(self, deadline: float, timeout: float = 30.0):
        fd = self.proc.stdout.fileno()
        while True:
            idx = self._buf.find(b"\n")
            if idx >= 0:
                line = self._buf[: idx + 1]
                self._buf = self._buf[idx + 1 :]
                return line
            if self._eof:
                if self._buf:
                    line = self._buf
                    self._buf = b""
                    return line
                raise EOFError(self.stderr_tail())
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"timed out after {timeout}s waiting for sidecar output; "
                    f"stderr={self.stderr_tail()!r}"
                )
            ready, _, _ = select.select([fd], [], [], remaining)
            if not ready:
                raise TimeoutError(
                    f"timed out after {timeout}s waiting for sidecar output; "
                    f"stderr={self.stderr_tail()!r}"
                )
            chunk = os.read(fd, 65536)
            if chunk == b"":
                self._eof = True
            else:
                self._buf += chunk

    def read_message(self, timeout=30.0):
        deadline = time.monotonic() + timeout
        while True:
            raw = self._read_raw_line(deadline, timeout)
            content = raw.rstrip(b"\r\n")
            if not content:
                continue
            self.raw_stdout_frames.append(content)
            try:
                text = content.decode("utf-8")
            except UnicodeDecodeError as exc:
                raise ProtocolViolation(
                    f"sidecar stdout frame is not UTF-8: {exc}"
                )
            if any(ord(ch) > 127 for ch in text):
                raise ProtocolViolation(
                    f"sidecar stdout frame is not ASCII (ensure_ascii): {text!r}"
                )
            try:
                msg = json.loads(text)
            except Exception as exc:
                raise ProtocolViolation(
                    f"sidecar stdout line is not JSON: {exc}: {text!r}"
                )
            if not isinstance(msg, dict) or msg.get("jsonrpc") != "2.0":
                raise ProtocolViolation(f"invalid bridge frame: {msg!r}")
            return msg

    def next_request_id(self) -> str:
        self.request_seq += 1
        return f"h{self.request_seq}"

    def send_request_raw(self, method: str, params: dict) -> str:
        request_id = self.next_request_id()
        self.write_obj(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "method": method,
                "params": params,
            }
        )
        return request_id

    # -- host.exec broker -------------------------------------------------

    def _exec_error(self, rpc_id, argv, reason, message):
        return {
            "jsonrpc": "2.0",
            "id": rpc_id,
            "error": {
                "code": -32010,
                "message": message,
                "data": {
                    "kind": "exec_denied",
                    "argv": argv,
                    "reason": reason,
                },
            },
        }

    def build_exec_response(self, msg: dict) -> dict:
        rpc_id = msg.get("id")
        params = msg.get("params")
        if not isinstance(params, dict):
            return self._exec_error(
                rpc_id,
                [],
                "invalid_argv",
                "host.exec denied: argv must be a non-empty array of strings",
            )
        argv = params.get("argv")
        if (
            not isinstance(argv, list)
            or not argv
            or not all(isinstance(item, str) for item in argv)
        ):
            return self._exec_error(
                rpc_id,
                argv if isinstance(argv, list) else [],
                "invalid_argv",
                "host.exec denied: argv must be a non-empty array of strings",
            )
        self.exec_requests.append(params)
        if self.forced_exec_error is not None:
            forced = self.forced_exec_error
            self.forced_exec_error = None
            return {
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {
                    "code": forced["code"],
                    "message": forced["message"],
                    "data": forced.get(
                        "data",
                        {"kind": "spawn_failed", "argv": argv, "reason": "spawn_failed"},
                    ),
                },
            }
        argv0 = argv[0]
        if argv0 not in self.allowed_exec:
            return self._exec_error(
                rpc_id,
                argv,
                "executable_not_allowlisted",
                f"host.exec denied: executable not allowlisted: '{argv0}'",
            )
        env = params.get("env")
        if env is not None and not self.allow_env_override:
            return self._exec_error(
                rpc_id,
                argv,
                "env_override_denied",
                "host.exec denied: environment override is not allowed by bridge policy",
            )
        raw_cwd = params.get("cwd")
        if raw_cwd is None:
            candidate = self.workspace
            raw_label = str(self.workspace)
        else:
            raw_label = str(raw_cwd)
            if not isinstance(raw_cwd, str):
                return self._exec_error(
                    rpc_id,
                    argv,
                    "invalid_cwd",
                    f"host.exec denied: invalid cwd: {raw_label}",
                )
            candidate = (
                Path(raw_cwd)
                if os.path.isabs(raw_cwd)
                else self.workspace / raw_cwd
            )
        try:
            canonical_cwd = candidate.resolve(strict=True)
        except Exception:
            return self._exec_error(
                rpc_id,
                argv,
                "invalid_cwd",
                f"host.exec denied: invalid cwd: {raw_label}",
            )
        if not canonical_cwd.is_dir():
            return self._exec_error(
                rpc_id,
                argv,
                "invalid_cwd",
                f"host.exec denied: invalid cwd: {raw_label}",
            )
        if (
            canonical_cwd != self.workspace
            and self.workspace not in canonical_cwd.parents
        ):
            return self._exec_error(
                rpc_id,
                argv,
                "cwd_outside_workspace",
                f"host.exec denied: cwd outside workspace: {canonical_cwd}",
            )
        raw_timeout = params.get("timeout")
        if raw_timeout is None or raw_timeout == 0:
            effective_timeout = self.default_timeout
        else:
            effective_timeout = raw_timeout
        if effective_timeout > self.max_timeout:
            return self._exec_error(
                rpc_id,
                argv,
                "timeout_exceeds_policy",
                f"host.exec denied: timeout {effective_timeout} exceeds bridge policy maximum {self.max_timeout}s",
            )
        started_at = datetime.now(timezone.utc).isoformat()
        t0 = time.monotonic()
        try:
            proc = subprocess.Popen(
                argv,
                cwd=str(canonical_cwd),
                env=self.command_env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                errors="replace",
                start_new_session=True,
            )
        except FileNotFoundError as exc:
            return {
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {
                    "code": -32011,
                    "message": (
                        f"required CLI not found on PATH: {argv0!r} ({exc}). "
                        "The kernel orchestrates real local CLIs; install it or fix PATH."
                    ),
                    "data": {
                        "kind": "spawn_failed",
                        "argv": argv,
                        "reason": "spawn_failed",
                    },
                },
            }
        timed_out = False
        try:
            stdout, stderr = proc.communicate(timeout=effective_timeout)
            returncode = proc.returncode
        except subprocess.TimeoutExpired as exc:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                stdout, stderr = proc.communicate(timeout=1.0)
            except Exception:
                stdout = _as_text(exc.stdout)
                stderr = _as_text(exc.stderr)
            returncode = -1
            timed_out = True
            stderr = (
                _as_text(stderr)
                + f"\n[grounded-kernel] TIMEOUT after {effective_timeout}s; output above is partial."
            )
        duration_ms = int((time.monotonic() - t0) * 1000)
        receipt = {
            "argv": list(argv),
            "cwd": str(canonical_cwd),
            "returncode": returncode,
            "stdout": _as_text(stdout),
            "stderr": _as_text(stderr),
            "started_at": started_at,
            "duration_ms": duration_ms,
            "timed_out": timed_out,
            "stdin": "",
            "sha256": "",
            "prev_sha256": "",
        }
        receipt = seal_receipt(receipt)
        invoke_id = params.get("invoke_id")
        self.issued_by_invoke.setdefault(invoke_id, []).append(receipt)
        return {
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {"receipt": receipt},
        }

    def request(self, method: str, params: dict, timeout=30.0):
        request_id = self.send_request_raw(method, params)
        deadline = time.monotonic() + timeout
        while True:
            msg = self.read_message(timeout=max(0.001, deadline - time.monotonic()))
            if msg.get("method") == "host.exec" and "id" in msg:
                response = self.build_exec_response(msg)
                self.write_obj(response)
                continue
            if "method" in msg:
                raise ProtocolViolation(
                    f"unexpected request from sidecar: {msg!r}"
                )
            if msg.get("id") != request_id:
                raise ProtocolViolation(
                    f"response id mismatch: expected {request_id!r}, got {msg.get('id')!r}"
                )
            return msg

    def list_plugins(self):
        return self.request("list_plugins", {})

    def manifest(self, plugin: str, session: dict = None):
        return self.request(
            "manifest",
            {"plugin": plugin, "session": session or self.session},
        )

    def invoke(
        self,
        plugin: str,
        verb: str,
        args: dict = None,
        budget: int = 400,
        session: dict = None,
    ):
        return self.request(
            "invoke",
            {
                "plugin": plugin,
                "verb": verb,
                "verb_name": f"{plugin}.{verb}",
                "args": {} if args is None else args,
                "budget": budget,
                "session": session or self.session,
            },
        )

    def shutdown(self, timeout=5.0):
        try:
            msg = self.request("shutdown", {}, timeout=timeout)
        except EOFError:
            return self.proc.wait(timeout=timeout)
        if msg.get("result") != {"ok": True}:
            raise AssertionError(f"unexpected shutdown response: {msg!r}")
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.kill()
            raise AssertionError("sidecar did not exit within shutdown timeout")

    def kill(self):
        try:
            os.killpg(self.proc.pid, signal.SIGKILL)
        except OSError:
            try:
                self.proc.kill()
            except Exception:
                pass
        try:
            return self.proc.wait(timeout=5)
        except Exception:
            return None

    def stderr_tail(self, limit=2000):
        return "\n".join(self.stderr_lines)[-limit:]

    def close(self):
        try:
            if self.proc.poll() is None:
                try:
                    self.shutdown()
                except Exception:
                    self.kill()
        finally:
            for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
                try:
                    if stream:
                        stream.close()
                except Exception:
                    pass
            if self._stderr_thread is not None:
                self._stderr_thread.join(timeout=1.0)


def oracle_query(code: str, temp: TempSession, timeout=30):
    env = dict(temp.session_env)
    env["PYTHONPATH"] = str(ORACLE_SRC)
    result = subprocess.run(
        [str(VENV_PYTHON), "-c", code],
        cwd=str(temp.ws),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"oracle query failed ({result.returncode}): {result.stderr}"
        )
    return json.loads(result.stdout)


def oracle_registry(temp: TempSession) -> dict:
    return oracle_query(
        "import json, grounded_kernel.plugins as p; "
        "print(json.dumps(p._PLUGIN_REGISTRY, ensure_ascii=True))",
        temp,
    )


def oracle_manifest(plugin: str, temp: TempSession) -> dict:
    code = (
        "import importlib, json, grounded_kernel.plugins as p; "
        f"entry = p._PLUGIN_REGISTRY[{plugin!r}]; "
        "m = importlib.import_module(entry['module']); "
        "print(json.dumps({'manifest': m.manifest(), 'verbs': m.VERBS}, ensure_ascii=True))"
    )
    return oracle_query(code, temp)
