"""Shared JSON-RPC stdio harness for Phase 1 conformance fixture sidecars.

Fixtures are test-only adapters. They are intentionally simple and are
excluded from the production sidecar source-audit cases (CASES.md §F).
"""

import json
import os
import sys
import time


class RpcError(Exception):
    def __init__(self, code, text, rpc_code=-32000):
        self.code = code
        self.text = text
        self.rpc_code = rpc_code
        message = text if text.startswith(code + ":") else f"{code}: {text}"
        super().__init__(message)
        self.message = message


class RawResponse:
    def __init__(self, obj):
        self.obj = obj


def append_log(env_name, line):
    path = os.environ.get(env_name)
    if not path:
        return
    with open(path, "a", encoding="utf-8") as fh:
        fh.write(line + "\n")


class Sidecar:
    def __init__(self, script_file, manifest=None):
        base = os.path.dirname(os.path.abspath(script_file))
        if manifest is None:
            with open(os.path.join(base, "manifest.json"), "r", encoding="utf-8") as fh:
                manifest = json.load(fh)
        self.manifest = manifest
        self.initialized = False
        self.cb_counter = 0
        self.adapter_id = manifest["adapter"]["id"]

    def log_method(self, method):
        append_log("GKH_FIXTURE_CALL_LOG", "METHOD " + method)

    def send(self, obj):
        data = json.dumps(obj, separators=(",", ":"), ensure_ascii=True)
        sys.stdout.write(data + "\n")
        sys.stdout.flush()

    def send_result(self, req_id, result):
        self.send({"jsonrpc": "2.0", "id": req_id, "result": result})

    def send_error(self, req_id, rpc_code, code, text):
        message = text if text.startswith(code + ":") else f"{code}: {text}"
        self.send(
            {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": rpc_code,
                    "message": message,
                    "data": {"code": code},
                },
            }
        )

    def request_host_exec(self, params, id_override=None):
        self.cb_counter += 1
        req_id = id_override if id_override is not None else f"cb-{self.cb_counter}"
        self.send(
            {
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "host/exec",
                "params": params,
            }
        )
        while True:
            line = sys.stdin.readline()
            if line == "":
                raise RpcError("PROTOCOL_ERROR", "host closed stdin while waiting for callback")
            line = line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except Exception as exc:  # noqa: BLE001 - fixture
                raise RpcError("PROTOCOL_ERROR", f"bad JSON from host: {exc}")
            if not isinstance(msg, dict):
                continue
            if msg.get("id") != req_id:
                # Responses to other requests/notifications are not expected here.
                continue
            if "error" in msg:
                err = msg["error"]
                data = err.get("data") or {}
                code = data.get("code", "ADAPTER_ERROR")
                text = err.get("message", code)
                raise RpcError(code, text, rpc_code=err.get("code", -32001))
            result = msg.get("result")
            if not isinstance(result, dict):
                raise RpcError("PROTOCOL_ERROR", "callback result is not an object")
            return result

    def serve(
        self,
        on_invoke,
        on_initialize=None,
        prelude_stdout=None,
        exit_after_initialize=False,
        startup=None,
    ):
        append_log("GKH_FIXTURE_CALL_LOG", "SPAWN")
        pidfile = os.environ.get("GKH_FIXTURE_PIDFILE")
        if pidfile:
            with open(pidfile, "w", encoding="utf-8") as fh:
                fh.write(str(os.getpid()) + "\n")
        if startup is not None:
            startup(self)
        if prelude_stdout:
            sys.stdout.write(prelude_stdout)
            sys.stdout.flush()
        while True:
            line = sys.stdin.readline()
            if line == "":
                return 0
            line = line.strip()
            if not line:
                continue
            try:
                req = json.loads(line)
            except Exception:
                self.send(
                    {
                        "jsonrpc": "2.0",
                        "id": None,
                        "error": {"code": -32700, "message": "parse error"},
                    }
                )
                continue
            if not isinstance(req, dict) or "method" not in req:
                continue
            method = req.get("method")
            req_id = req.get("id")
            params = req.get("params") if isinstance(req.get("params"), dict) else {}
            if req_id is None:
                # Notification (e.g. cancel). Ignore.
                continue
            self.log_method(method)
            try:
                if method == "manifest":
                    self.send_result(req_id, self.manifest)
                elif method == "initialize":
                    if on_initialize is not None:
                        result = on_initialize(self, params)
                    else:
                        if params.get("protocol_version") != "gkh-adapter/1.0":
                            raise RpcError("PROTOCOL_ERROR", "unsupported protocol_version")
                        result = {
                            "ok": True,
                            "protocol_version": "gkh-adapter/1.0",
                            "adapter_id": self.adapter_id,
                        }
                    self.initialized = True
                    self.send_result(req_id, result)
                    if exit_after_initialize:
                        sys.stdout.flush()
                        os._exit(0)
                elif method == "invoke":
                    if not self.initialized:
                        raise RpcError("PROTOCOL_ERROR", "invoke before initialize")
                    result = on_invoke(self, params, req_id)
                    if isinstance(result, RawResponse):
                        self.send(result.obj)
                    else:
                        self.send_result(req_id, result)
                elif method == "health":
                    self.send_result(req_id, {"ok": True, "adapter_id": self.adapter_id})
                elif method == "shutdown":
                    self.send_result(req_id, {"ok": True})
                    return 0
                else:
                    self.send_error(req_id, -32601, "UNKNOWN_METHOD", "unknown method")
            except RpcError as exc:
                self.send_error(req_id, exc.rpc_code, exc.code, exc.text)
            except SystemExit:
                raise
            except Exception as exc:  # noqa: BLE001 - fixture
                self.send_error(req_id, -32603, "ADAPTER_ERROR", str(exc))


def normalize_path(params):
    args = params.get("args") or {}
    path = args.get("path", ".")
    if not isinstance(path, str):
        path = "."
    return path


def sleep(seconds):
    time.sleep(seconds)
