"""Python control adapter for the gkh-adapter/1.0 protocol.

Reuses the real grounded-kernel gitops plugin (``git_status``) and wires its
``ctx.run`` hook to host-brokered ``host/exec`` callbacks over line-delimited
JSON-RPC 2.0 on stdio. The adapter returns payloads only; the host owns
receipts, budgets, provenance and envelopes.
"""

import json
import sys
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[3]
_KERNEL_SRC = str(_REPO_ROOT / "grounded-kernel" / "src")
if _KERNEL_SRC not in sys.path:
    sys.path.insert(0, _KERNEL_SRC)

from grounded_kernel.plugins import gitops

PROTOCOL_VERSION = "gkh-adapter/1.0"
ADAPTER_ID = "python-gitops"
MAX_LINE_BYTES = 8388608


class AdapterError(Exception):
    def __init__(self, code, message, rpc_code=-32000):
        super().__init__(message)
        self.code = code
        self.message = message
        self.rpc_code = rpc_code


class _CommandResult:
    __slots__ = ("returncode", "stdout", "stderr")

    def __init__(self, returncode, stdout, stderr):
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr


def _manifest():
    verb = {
        "summary": "git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace",
        "keywords": [
            "git",
            "status",
            "repository",
            "working tree",
            "branch",
            "dirty",
            "changes",
        ],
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
        "required_permissions": {
            "exec": ["git"],
            "fs_read": [],
            "fs_write": [],
            "network": [],
        },
    }
    permissions = {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}
    return {
        "protocol_version": PROTOCOL_VERSION,
        "adapter": {
            "id": ADAPTER_ID,
            "language": "python",
            "transport": "stdio-jsonrpc",
        },
        "verbs": {"git_status": verb},
        "requested_permissions": permissions,
        "limits": {"max_output_bytes": 1048576},
    }


def _validate_args(args):
    if not isinstance(args, dict):
        raise AdapterError("INVALID_ARGS", "args must be a JSON object")
    for key in args:
        if key != "path":
            raise AdapterError("INVALID_ARGS", "unknown args key: %s" % key)
    path = args.get("path", ".")
    if not isinstance(path, str) or not path or "\x00" in path:
        raise AdapterError("INVALID_ARGS", "path must be a non-empty string without NUL")
    return path


class PythonGitopsAdapter:
    def __init__(self):
        self.initialized = False
        self.cb_counter = 0
        self.cancelled = set()
        self.current_invoke_id = None
        self.shutdown_requested = False

    # -- JSON-RPC I/O ----------------------------------------------------
    def _write(self, message):
        data = json.dumps(
            message, sort_keys=True, separators=(",", ":"), ensure_ascii=True
        ).encode("utf-8")
        sys.stdout.buffer.write(data + b"\n")
        sys.stdout.buffer.flush()

    def _send_result(self, request_id, result):
        self._write({"jsonrpc": "2.0", "id": request_id, "result": result})

    def _send_error(self, request_id, rpc_code, code, message):
        if not isinstance(message, str) or not message:
            message = "adapter failure"
        if not message.startswith(code + ": "):
            message = code + ": " + message
        self._write(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {
                    "code": rpc_code,
                    "message": message,
                    "data": {"code": code},
                },
            }
        )

    @staticmethod
    def _read_line():
        raw = sys.stdin.buffer.readline(MAX_LINE_BYTES + 1)
        if not raw:
            return None
        if len(raw) > MAX_LINE_BYTES:
            return b"__OVERSIZED__"
        return raw.rstrip(b"\r\n")

    def _read_message(self):
        while True:
            raw = self._read_line()
            if raw is None:
                return None
            if raw == b"__OVERSIZED__":
                raise AdapterError(
                    "PROTOCOL_ERROR", "input line exceeds 8388608 bytes"
                )
            if raw.strip() == b"":
                continue
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError as exc:
                self._send_error(
                    None, -32700, "PROTOCOL_ERROR", "invalid UTF-8 input: %s" % exc
                )
                continue
            try:
                return json.loads(text)
            except Exception as exc:
                self._send_error(
                    None, -32700, "PROTOCOL_ERROR", "parse error: %s" % exc
                )
                continue

    # -- adapter ctx hooks used by gitops.git_status ---------------------
    def respond(self, payload, receipts, budget=400):
        return payload

    def run(self, argv, receipts, timeout=None, cwd=None, env=None):
        result = self._host_exec(argv, cwd)
        receipt = result.get("receipt")
        if not isinstance(receipt, dict):
            raise AdapterError("ADAPTER_ERROR", "host/exec result missing receipt")
        returncode = receipt.get("returncode")
        stdout = receipt.get("stdout")
        stderr = receipt.get("stderr")
        if (
            type(returncode) is not int
            or not isinstance(stdout, str)
            or not isinstance(stderr, str)
        ):
            raise AdapterError("ADAPTER_ERROR", "malformed host/exec receipt")
        return _CommandResult(returncode, stdout, stderr)

    def _host_exec(self, argv, cwd=None):
        if (
            not isinstance(argv, (list, tuple))
            or not argv
            or not all(isinstance(a, str) and a != "" for a in argv)
        ):
            raise AdapterError("INVALID_ARGS", "argv must be a non-empty string array")
        self.cb_counter += 1
        callback_id = "cb-%d" % self.cb_counter
        params = {"argv": list(argv)}
        if cwd is not None:
            params["cwd"] = cwd
        self._write(
            {
                "jsonrpc": "2.0",
                "id": callback_id,
                "method": "host/exec",
                "params": params,
            }
        )
        response = self._wait_for_callback(callback_id)
        if "error" in response:
            error = response.get("error")
            data = error.get("data") if isinstance(error, dict) else None
            code = data.get("code") if isinstance(data, dict) else None
            if not isinstance(code, str) or not code:
                code = "ADAPTER_ERROR"
            message = error.get("message") if isinstance(error, dict) else None
            if not isinstance(message, str) or not message:
                message = "host/exec failed"
            if not message.startswith(code + ": "):
                message = code + ": " + message
            raise AdapterError(code, message)
        result = response.get("result")
        if not isinstance(result, dict):
            raise AdapterError("ADAPTER_ERROR", "malformed host/exec result")
        if result.get("ok") is not True:
            err = result.get("error")
            if isinstance(err, dict):
                code = err.get("code")
                message = err.get("message")
                if isinstance(code, str) and code:
                    if not isinstance(message, str) or not message:
                        message = "host/exec failed"
                    raise AdapterError(code, message)
            raise AdapterError("ADAPTER_ERROR", "host/exec result not ok")
        return result

    def _wait_for_callback(self, callback_id):
        while True:
            message = self._read_message()
            if message is None:
                raise AdapterError(
                    "PROTOCOL_ERROR", "stdin closed while awaiting host callback"
                )
            if not isinstance(message, dict):
                raise AdapterError("PROTOCOL_ERROR", "malformed JSON-RPC message")
            if "method" in message:
                method = message.get("method")
                if "id" not in message:
                    if method == "cancel":
                        params = message.get("params")
                        if isinstance(params, dict) and type(params.get("id")) is int:
                            self.cancelled.add(params["id"])
                    continue
                raise AdapterError(
                    "PROTOCOL_ERROR",
                    "received host request while callback is outstanding",
                )
            if "id" not in message:
                continue
            if message.get("id") == callback_id:
                return message

    # -- lifecycle / methods --------------------------------------------
    def initialize(self, params):
        if not isinstance(params, dict):
            raise AdapterError("PROTOCOL_ERROR", "initialize params must be an object")
        if params.get("protocol_version") != PROTOCOL_VERSION:
            raise AdapterError(
                "PROTOCOL_ERROR",
                "unsupported protocol_version %r" % (params.get("protocol_version"),),
            )
        self.initialized = True
        return {
            "ok": True,
            "protocol_version": PROTOCOL_VERSION,
            "adapter_id": ADAPTER_ID,
        }

    def invoke(self, request_id, params):
        if not self.initialized:
            raise AdapterError("PROTOCOL_ERROR", "invoke before initialize")
        if not isinstance(params, dict):
            raise AdapterError("PROTOCOL_ERROR", "invoke params must be an object")
        if params.get("protocol_version") != PROTOCOL_VERSION:
            raise AdapterError("PROTOCOL_ERROR", "unsupported protocol_version")
        verb = params.get("verb")
        if verb != "git_status":
            if isinstance(verb, str):
                raise AdapterError("UNKNOWN_VERB", "unknown verb: %s" % verb)
            raise AdapterError("PROTOCOL_ERROR", "invoke verb must be a string")
        path = _validate_args(params.get("args"))
        budget = params.get("budget", 400)
        if type(budget) is not int:
            budget = 400
        self.current_invoke_id = request_id
        try:
            payload = gitops.git_status(self, path=path, budget=budget)
        finally:
            self.current_invoke_id = None
        if request_id in self.cancelled:
            self.cancelled.discard(request_id)
            raise AdapterError("CANCELLED", "invoke cancelled")
        if not isinstance(payload, dict):
            raise AdapterError("ADAPTER_ERROR", "plugin returned non-object payload")
        return {"payload": payload}

    def handle_message(self, message):
        if not isinstance(message, dict):
            self._send_error(None, -32600, "PROTOCOL_ERROR", "invalid request")
            return
        if "method" not in message:
            if "error" in message or "result" in message:
                return
            self._send_error(
                message.get("id"), -32600, "PROTOCOL_ERROR", "invalid request"
            )
            return
        method = message.get("method")
        if not isinstance(method, str):
            self._send_error(
                message.get("id"), -32600, "PROTOCOL_ERROR", "invalid method"
            )
            return
        if "id" not in message:
            if method == "cancel":
                params = message.get("params")
                if isinstance(params, dict) and type(params.get("id")) is int:
                    self.cancelled.add(params["id"])
            return
        request_id = message.get("id")
        if message.get("jsonrpc") != "2.0":
            self._send_error(
                request_id, -32600, "PROTOCOL_ERROR", "jsonrpc must be 2.0"
            )
            return
        if type(request_id) is not int or request_id < 0:
            self._send_error(
                request_id, -32600, "PROTOCOL_ERROR", "invalid request id"
            )
            return
        params = message.get("params", {})
        try:
            if method == "manifest":
                result = _manifest()
            elif method == "initialize":
                result = self.initialize(params)
            elif method == "invoke":
                result = self.invoke(request_id, params)
            elif method == "health":
                result = {"ok": True, "adapter_id": ADAPTER_ID}
            elif method == "shutdown":
                result = {"ok": True}
                self.shutdown_requested = True
            else:
                raise AdapterError(
                    "UNKNOWN_METHOD",
                    "unknown method: %s" % method,
                    rpc_code=-32601,
                )
        except AdapterError as exc:
            self._send_error(request_id, exc.rpc_code, exc.code, exc.message)
            return
        except Exception as exc:
            self._send_error(
                request_id, -32603, "ADAPTER_ERROR", "internal error: %s" % exc
            )
            return
        self._send_result(request_id, result)

    def serve(self):
        while not self.shutdown_requested:
            try:
                message = self._read_message()
            except AdapterError as exc:
                self._send_error(None, -32700, exc.code, exc.message)
                break
            if message is None:
                break
            self.handle_message(message)


def main():
    adapter = PythonGitopsAdapter()
    adapter.serve()
    return 0


if __name__ == "__main__":
    sys.exit(main())
