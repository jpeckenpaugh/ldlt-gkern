#!/usr/bin/env python3
"""GKH Phase 2 persistent Python plugin sidecar (gkh-plugin-bridge/1.0).

Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout over the real
``grounded_kernel.plugins`` modules.  Plugin commands are never executed here:
every ``ctx.run`` becomes a ``host.exec`` callback to the Rust kernel, which
owns policy, execution, receipts, and final Response construction.

stdout is protocol-only; diagnostics go to stderr.
"""

from __future__ import annotations

import importlib
import importlib.util
import json
import os
import sys
from pathlib import Path

MAX_FRAME_BYTES = 16 * 1024 * 1024
MAX_FRAME_LIMIT_LABEL = "16 MiB"


def _ensure_real_package_on_path() -> None:
    """Prefer the real package supplied via PYTHONPATH; fall back to the repo."""
    here = Path(__file__).resolve().parent
    src = here.parent.parent / "grounded-kernel" / "src"
    if src.is_dir():
        src_str = str(src)
        if src_str not in sys.path:
            sys.path.insert(0, src_str)


_ensure_real_package_on_path()

from grounded_kernel.errors import KernelError  # noqa: E402
from grounded_kernel.receipts import CommandReceipt  # noqa: E402


class ProtocolFatal(BaseException):
    """Fatal wire/protocol violation: log to stderr and exit nonzero."""


class RpcError(Exception):
    def __init__(self, code: int, message: str, data=None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.data = data


def _log_err(message: str) -> None:
    try:
        sys.stderr.write(f"plugin_host: {message}\n")
        sys.stderr.flush()
    except Exception:
        pass


def _send_message(obj: dict) -> None:
    line = json.dumps(obj, ensure_ascii=True, separators=(",", ":"))
    try:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()
    except BrokenPipeError:
        raise ProtocolFatal("stdout is closed")


def _read_frame_line():
    """Return one decoded NDJSON frame, None on EOF.

    Raises ProtocolFatal if the frame exceeds the 16 MiB wire limit, and
    ValueError on invalid UTF-8 (handled as a parse error by the request
    loop, fatal while awaiting a callback response).
    """
    raw = sys.stdin.buffer.readline(MAX_FRAME_BYTES + 2)
    if raw == b"":
        return None
    content = raw[:-1] if raw.endswith(b"\n") else raw
    if len(content) > MAX_FRAME_BYTES:
        raise ProtocolFatal(
            f"frame exceeds {MAX_FRAME_LIMIT_LABEL}"
        )
    try:
        return content.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"frame is not valid UTF-8: {exc}") from exc


# ---------------------------------------------------------------------------
# Registry and plugin state
# ---------------------------------------------------------------------------

_registry_cache = None
_plugin_states: dict[str, "PluginState"] = {}
_callback_seq = 0


def _registry() -> dict:
    global _registry_cache
    if _registry_cache is None:
        import grounded_kernel.plugins as _plugins_package

        _registry_cache = _plugins_package._PLUGIN_REGISTRY
    return _registry_cache


class PluginState:
    def __init__(self, name: str, module_path: str):
        self.name = name
        self.module_path = module_path
        self.module = None
        self.manifest = None
        self.verbs = None
        self.loaded = False
        self.quarantined = False
        self.quarantine_reason = None


def _state_for(name: str, module_path: str) -> PluginState:
    state = _plugin_states.get(name)
    if state is None:
        state = PluginState(name, module_path)
        _plugin_states[name] = state
    return state


def _load_plugin(name: str, module_path: str) -> PluginState:
    """Mirror grounded_kernel.plugins.PluginHandle._load exactly."""
    state = _state_for(name, module_path)
    if state.loaded or state.quarantined:
        return state

    try:
        if module_path.endswith(".py") or "/" in module_path:
            file_path = Path(module_path)
            spec = importlib.util.spec_from_file_location(name, file_path)
            if spec is None or spec.loader is None:
                raise ImportError(f"Could not load spec for {file_path}")
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
        else:
            module = importlib.import_module(module_path)
    except Exception as exc:
        state.quarantined = True
        state.quarantine_reason = (
            f"import of {module_path} failed: {type(exc).__name__}: {exc}"
        )
        return state

    try:
        errors = []
        manifest_fn = getattr(module, "manifest", None)
        if not callable(manifest_fn):
            errors.append("module has no manifest() callable")
            manifest = None
        else:
            manifest = manifest_fn()
            if (
                not isinstance(manifest, dict)
                or not manifest.get("name")
                or not manifest.get("purpose")
            ):
                errors.append(
                    "manifest() must return {'name': ..., 'purpose': ...}"
                )
        verbs = getattr(module, "VERBS", None)
        if not isinstance(verbs, dict) or not verbs:
            errors.append("VERBS must be a non-empty dict of verb -> usage line")
        else:
            missing = [
                v for v in verbs if not callable(getattr(module, v, None))
            ]
            if missing:
                errors.append(
                    f"VERBS names with no module-level callable: {missing}"
                )
        if errors:
            state.quarantined = True
            state.quarantine_reason = (
                "contract violation at load: " + "; ".join(errors)
            )
            return state
    except Exception as exc:
        state.quarantined = True
        state.quarantine_reason = (
            f"contract validation raised {type(exc).__name__}: {exc}"
        )
        return state

    state.module = module
    state.manifest = manifest
    state.verbs = dict(verbs)
    state.loaded = True
    return state


# ---------------------------------------------------------------------------
# Session/fake kernel and plugin context
# ---------------------------------------------------------------------------


def _validate_session(session) -> dict:
    if not isinstance(session, dict):
        raise RpcError(-32602, "Invalid params: 'session' must be an object")
    for key in ("workspace", "atheneum_db", "session_id", "project"):
        value = session.get(key)
        if not isinstance(value, str) or not value:
            raise RpcError(
                -32602,
                f"Invalid params: session.{key} must be a non-empty string",
            )
    git_head = session.get("git_head")
    if git_head is not None and not isinstance(git_head, str):
        raise RpcError(
            -32602, "Invalid params: session.git_head must be a string or null"
        )
    return session


def _enter_workspace(session: dict) -> None:
    try:
        os.chdir(session["workspace"])
    except OSError as exc:
        raise RpcError(
            -32602,
            f"Invalid params: cannot use session.workspace as cwd: {exc}",
        )


class _FakeKernel:
    """Minimal oracle-compatible kernel attributes for in-scope plugins."""

    def __init__(self, session: dict):
        self._cwd = session["workspace"]
        self._db = None
        self._atheneum_db = session["atheneum_db"]
        self._git_head = session.get("git_head")
        self._session_id = session["session_id"]
        self._project = session["project"]

    def _dbs(self) -> dict:
        return {"atheneum": self._atheneum_db}


class BridgeResponse:
    """Captured ctx.respond() result; Rust builds the real Response."""

    __slots__ = ("verb_name", "payload", "receipts", "budget")

    def __init__(self, verb_name, payload, receipts, budget):
        self.verb_name = verb_name
        self.payload = payload
        self.receipts = list(receipts)
        self.budget = budget


class _Invocation:
    def __init__(self, invoke_id, plugin: str, verb: str):
        self.invoke_id = invoke_id
        self.plugin = plugin
        self.verb = verb
        self.issued: list[CommandReceipt] = []


def _next_callback_id() -> str:
    global _callback_seq
    _callback_seq += 1
    return f"c{_callback_seq}"


def _receipt_from_wire(receipt) -> CommandReceipt:
    if not isinstance(receipt, dict):
        raise ProtocolFatal("host.exec result.receipt must be an object")
    required = (
        "argv",
        "cwd",
        "returncode",
        "stdout",
        "stderr",
        "started_at",
        "duration_ms",
        "timed_out",
        "stdin",
        "sha256",
        "prev_sha256",
    )
    missing = [key for key in required if key not in receipt]
    if missing:
        raise ProtocolFatal(
            f"host.exec receipt missing fields: {', '.join(missing)}"
        )
    argv = receipt["argv"]
    if not isinstance(argv, list) or not all(isinstance(a, str) for a in argv):
        raise ProtocolFatal("host.exec receipt.argv must be an array of strings")
    try:
        return CommandReceipt(
            argv=tuple(argv),
            cwd=receipt["cwd"],
            returncode=receipt["returncode"],
            stdout=receipt["stdout"],
            stderr=receipt["stderr"],
            started_at=receipt["started_at"],
            duration_ms=receipt["duration_ms"],
            timed_out=receipt["timed_out"],
            stdin=receipt["stdin"],
            sha256=receipt["sha256"],
            prev_sha256=receipt["prev_sha256"],
        )
    except Exception as exc:
        raise ProtocolFatal(
            f"host.exec receipt could not be constructed: "
            f"{type(exc).__name__}: {exc}"
        ) from exc


def _await_callback_response(expected_id: str) -> dict:
    while True:
        try:
            line = _read_frame_line()
        except ValueError as exc:
            raise ProtocolFatal(
                f"invalid frame while awaiting host.exec response: {exc}"
            )
        if line is None:
            raise ProtocolFatal(
                "unexpected EOF while awaiting host.exec response"
            )
        if line.strip() == "":
            continue
        try:
            msg = json.loads(line)
        except Exception as exc:
            raise ProtocolFatal(
                f"malformed JSON while awaiting host.exec response: {exc}"
            )
        if not isinstance(msg, dict):
            raise ProtocolFatal(
                "non-object message while awaiting host.exec response"
            )
        if msg.get("jsonrpc") != "2.0":
            raise ProtocolFatal(
                "invalid jsonrpc version while awaiting host.exec response"
            )
        if "method" in msg:
            raise ProtocolFatal(
                "unexpected nested request while awaiting host.exec response"
            )
        if msg.get("id") != expected_id:
            raise ProtocolFatal(
                f"mismatched callback response id: expected "
                f"{expected_id!r}, got {msg.get('id')!r}"
            )
        has_result = "result" in msg
        has_error = "error" in msg
        if has_result == has_error:
            raise ProtocolFatal(
                "callback response must contain exactly one of result/error"
            )
        return msg


class BridgeContext:
    """PluginContext-compatible shim that routes commands to host.exec."""

    def __init__(self, kernel: _FakeKernel, verb_name: str, invocation: _Invocation):
        self._kernel = kernel
        self.verb_name = verb_name
        self.config: dict = {}
        self._invocation = invocation

    @property
    def kernel(self):
        return self._kernel

    def respond(self, payload, receipts, budget):
        return BridgeResponse(self.verb_name, payload, receipts, budget)

    def run(self, argv, receipts, timeout=None, cwd=None, env=None):
        invocation = self._invocation
        callback_id = _next_callback_id()
        request = {
            "jsonrpc": "2.0",
            "id": callback_id,
            "method": "host.exec",
            "params": {
                "invoke_id": invocation.invoke_id,
                "plugin": invocation.plugin,
                "verb": invocation.verb,
                "argv": argv,
                "cwd": cwd,
                "timeout": timeout,
                "env": env,
            },
        }
        try:
            json.dumps(request, ensure_ascii=True, separators=(",", ":"))
        except (TypeError, ValueError) as exc:
            raise KernelError(
                f"host.exec request is not JSON-serializable: {exc}"
            ) from exc
        _send_message(request)
        response = _await_callback_response(callback_id)
        if "error" in response:
            error = response["error"]
            if isinstance(error, dict) and isinstance(error.get("message"), str):
                message = error["message"]
            else:
                message = "host.exec failed"
            raise KernelError(message)
        result = response.get("result")
        if not isinstance(result, dict) or "receipt" not in result:
            raise ProtocolFatal(
                "host.exec response result must be an object with 'receipt'"
            )
        receipt = _receipt_from_wire(result["receipt"])
        receipts.append(receipt)
        invocation.issued.append(receipt)
        return receipt


# ---------------------------------------------------------------------------
# Method handlers
# ---------------------------------------------------------------------------


def _unknown_plugin_error(name: str, registry: dict) -> RpcError:
    names = ", ".join(sorted(registry))
    return RpcError(
        -32001,
        f"Unknown plugin {name!r}. Registered plugins: {names}",
        {"kind": "unknown_plugin", "plugin": name},
    )


def _handle_list_plugins() -> dict:
    registry = _registry()
    out_registry = {}
    out_listing = {}
    for name in sorted(registry):
        entry = registry[name]
        out_registry[name] = {
            "module": entry["module"],
            "purpose": entry["purpose"],
            "verbs": dict(entry.get("verbs", {})),
        }
        out_listing[name] = f"{name} — {entry['purpose']}"
    return {"registry": out_registry, "listing": out_listing, "count": len(out_registry)}


def _handle_manifest(params: dict) -> dict:
    plugin = params.get("plugin")
    if not isinstance(plugin, str) or not plugin:
        raise RpcError(
            -32602, "Invalid params: 'plugin' must be a non-empty string"
        )
    registry = _registry()
    if plugin not in registry:
        raise _unknown_plugin_error(plugin, registry)
    session = _validate_session(params.get("session"))
    _enter_workspace(session)
    state = _load_plugin(plugin, registry[plugin]["module"])
    if state.quarantined:
        return {
            "plugin": plugin,
            "status": "quarantined",
            "manifest": None,
            "verbs": None,
            "quarantine_reason": state.quarantine_reason,
        }
    return {
        "plugin": plugin,
        "status": "loaded",
        "manifest": state.manifest,
        "verbs": state.verbs,
        "quarantine_reason": None,
    }


def _serialize_receipt(receipt) -> dict:
    if isinstance(receipt, CommandReceipt):
        return receipt.to_dict()
    if isinstance(receipt, dict):
        return receipt
    to_dict = getattr(receipt, "to_dict", None)
    if callable(to_dict):
        converted = to_dict()
        if isinstance(converted, dict):
            return converted
    raise TypeError(
        f"receipt is {type(receipt).__name__}, not a CommandReceipt or dict"
    )


def _quarantine_state(state: PluginState, reason: str) -> None:
    state.quarantined = True
    state.quarantine_reason = reason


def _handle_invoke(params: dict, request_id) -> dict:
    plugin = params.get("plugin")
    verb = params.get("verb")
    if not isinstance(plugin, str) or not plugin:
        raise RpcError(
            -32602, "Invalid params: 'plugin' must be a non-empty string"
        )
    if not isinstance(verb, str) or not verb:
        raise RpcError(
            -32602, "Invalid params: 'verb' must be a non-empty string"
        )
    registry = _registry()
    if plugin not in registry:
        raise _unknown_plugin_error(plugin, registry)
    session = _validate_session(params.get("session"))
    _enter_workspace(session)
    args = params.get("args", {})
    if not isinstance(args, dict):
        raise RpcError(-32602, "Invalid params: 'args' must be an object")
    budget = params.get("budget", 400)
    verb_name = params.get("verb_name")
    if not isinstance(verb_name, str) or not verb_name:
        verb_name = f"{plugin}.{verb}"

    state = _load_plugin(plugin, registry[plugin]["module"])
    if state.quarantined:
        raise RpcError(
            -32003,
            state.quarantine_reason
            or f"plugin {plugin!r} is quarantined",
            {
                "kind": "quarantined",
                "plugin": plugin,
                "verb": verb,
                "quarantine_reason": state.quarantine_reason,
            },
        )
    verbs = state.verbs or {}
    if verb not in verbs:
        usage = "\n".join(f"  {line}" for line in verbs.values())
        message = (
            f"Unknown verb {verb!r} on plugin {plugin!r}.\n"
            f"Valid plugin verbs:\n{usage}"
        )
        raise RpcError(
            -32002,
            message,
            {
                "kind": "unknown_verb",
                "plugin": plugin,
                "verb": verb,
                "verbs": dict(verbs),
            },
        )

    fn = getattr(state.module, verb)
    kernel = _FakeKernel(session)
    invocation = _Invocation(request_id, plugin, verb)
    ctx = BridgeContext(kernel, verb_name, invocation)

    try:
        result = fn(ctx, budget=budget, **args)
    except Exception as exc:
        reason = f"{plugin}.{verb} raised {type(exc).__name__}: {exc}"
        _quarantine_state(state, reason)
        return {"kind": "quarantined", "failure": reason}

    if not isinstance(result, BridgeResponse):
        reason = (
            f"{plugin}.{verb} returned {type(result).__name__}, not a Response; "
            "plugin output must flow through ctx.respond() so the provenance "
            "and budget machinery applies"
        )
        _quarantine_state(state, reason)
        return {"kind": "quarantined", "failure": reason}

    if not isinstance(result.payload, dict):
        reason = (
            f"{plugin}.{verb} returned a response with non-object payload "
            "(plugin response payloads must be JSON objects)"
        )
        _quarantine_state(state, reason)
        return {"kind": "quarantined", "failure": reason}

    try:
        receipts_out = [
            _serialize_receipt(receipt) for receipt in result.receipts
        ]
    except Exception as exc:
        reason = (
            f"{plugin}.{verb} returned an invalid receipt: "
            f"{type(exc).__name__}: {exc}"
        )
        _quarantine_state(state, reason)
        return {"kind": "quarantined", "failure": reason}

    return {
        "kind": "response",
        "verb_name": result.verb_name,
        "payload": result.payload,
        "receipts": receipts_out,
        "budget": result.budget,
    }


# ---------------------------------------------------------------------------
# Wire loop
# ---------------------------------------------------------------------------


def _error_response(request_id, code: int, message: str, data=None) -> dict:
    error = {"code": code, "message": message}
    if data is not None:
        error["data"] = data
    return {"jsonrpc": "2.0", "id": request_id, "error": error}


def _result_response(request_id, result: dict) -> dict:
    return {"jsonrpc": "2.0", "id": request_id, "result": result}


def _valid_id(value) -> bool:
    return value is None or isinstance(value, str) or (
        isinstance(value, int) and not isinstance(value, bool)
    )


def serve() -> int:
    while True:
        try:
            line = _read_frame_line()
        except ValueError as exc:
            _send_message(_error_response(None, -32700, f"Parse error: {exc}"))
            continue
        if line is None:
            return 0
        if line.strip() == "":
            continue
        try:
            msg = json.loads(line)
        except Exception as exc:
            _send_message(_error_response(None, -32700, f"Parse error: {exc}"))
            continue
        if not isinstance(msg, dict):
            _send_message(
                _error_response(
                    None, -32600, "Invalid Request: message must be an object"
                )
            )
            continue
        request_id = msg.get("id")
        if "id" not in msg or not _valid_id(request_id):
            _send_message(
                _error_response(
                    None, -32600, "Invalid Request: missing or invalid id"
                )
            )
            continue
        if msg.get("jsonrpc") != "2.0":
            _send_message(
                _error_response(
                    request_id,
                    -32600,
                    "Invalid Request: jsonrpc must be '2.0'",
                )
            )
            continue
        method = msg.get("method")
        if not isinstance(method, str):
            _send_message(
                _error_response(
                    request_id, -32600, "Invalid Request: method must be a string"
                )
            )
            continue
        if "params" not in msg or not isinstance(msg["params"], dict):
            _send_message(
                _error_response(
                    request_id,
                    -32602,
                    "Invalid params: params must be a JSON object",
                )
            )
            continue
        params = msg["params"]

        try:
            if method == "shutdown":
                _send_message(_result_response(request_id, {"ok": True}))
                return 0
            if method == "list_plugins":
                result = _handle_list_plugins()
            elif method == "manifest":
                result = _handle_manifest(params)
            elif method == "invoke":
                result = _handle_invoke(params, request_id)
            else:
                _send_message(
                    _error_response(
                        request_id,
                        -32601,
                        f"Method not found: {method}",
                        {"kind": "unknown_method", "method": method},
                    )
                )
                continue
        except RpcError as exc:
            _send_message(
                _error_response(
                    request_id, exc.code, exc.message, exc.data
                )
            )
            continue
        except ProtocolFatal:
            raise
        except Exception as exc:
            _log_err(
                f"internal error handling {method}: "
                f"{type(exc).__name__}: {exc}"
            )
            _send_message(
                _error_response(
                    request_id,
                    -32603,
                    f"Internal error: {type(exc).__name__}: {exc}",
                    {"kind": "internal_error"},
                )
            )
            continue

        _send_message(_result_response(request_id, result))


def main() -> int:
    try:
        return serve()
    except ProtocolFatal as exc:
        _log_err(str(exc))
        return 1
    except BrokenPipeError:
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
