#!/usr/bin/env python3
"""GKH Phase 3 Python code-mode runner (`gkh-code-mode-rpc/1.0`).

Launched only as:

    <python> -I -B <runtimes_dir>/python_runner.py

Model code runs with restricted ``__builtins__`` and a static AST pre-check.
This is a deterrent for accidental misuse, NOT an OS sandbox: Python model code
runs with the runner user's OS privileges. All kernel effects are host-brokered
``k.call`` RPCs; the host owns responses, receipts, budgets and provenance.

``k.*`` is synchronous over NDJSON; while waiting for a k.call response the
runner ignores unrelated notifications (reserved ``cancel``).
"""

import ast
import builtins
import json
import sys

PROTOCOL_VERSION = "gkh-code-mode-rpc/1.0"
DEFAULT_MAX_FRAME_BYTES = 1048576
ERROR_MESSAGE_MAX_BYTES = 4096

STDIN = sys.stdin.buffer
STDOUT = sys.stdout.buffer

max_frame_bytes = DEFAULT_MAX_FRAME_BYTES
max_source_bytes = 65536
initialized = False
active_execute_id = None
next_call_id = 1
next_runner_request_id = 1
last_host_request_id = 0


class FrameError(Exception):
    """A host frame violated framing or size limits."""


class ForbiddenConstructError(Exception):
    """Static AST pre-check rejection."""


class KernelCallError(Exception):
    """Raised when the host rejects a k.call or the kernel returns an error."""

    def __init__(self, kernel_class, code, message):
        super().__init__("%s: %s" % (kernel_class, message))
        self.name = "KernelCallError"
        self.code = code
        setattr(self, "class", kernel_class)
        self.kernel_class = kernel_class


ALLOWED_BUILTINS = (
    "len",
    "range",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "set",
    "tuple",
    "max",
    "min",
    "sum",
    "zip",
    "enumerate",
    "reversed",
    "sorted",
    "all",
    "any",
    "isinstance",
    "Exception",
    "ValueError",
    "TypeError",
    "RuntimeError",
    "KeyError",
    "IndexError",
    "ZeroDivisionError",
)

FORBIDDEN_NAMES = {
    "os",
    "subprocess",
    "socket",
    "open",
    "eval",
    "exec",
    "compile",
    "getattr",
    "setattr",
    "delattr",
    "__import__",
    "globals",
    "locals",
    "vars",
    "input",
    "breakpoint",
    "exit",
    "quit",
}


def _truncate_utf8(text, max_bytes):
    value = str(text)
    encoded = value.encode("utf-8")
    if len(encoded) <= max_bytes:
        return value
    return encoded[:max_bytes].decode("utf-8", "ignore")


def _write_frame(value):
    line = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    STDOUT.write(line.encode("utf-8") + b"\n")
    STDOUT.flush()


def _protocol_error(request_id, code, message):
    _write_frame(
        {
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {
                "code": code,
                "message": message,
                "data": {"class": "ProtocolError"},
            },
        }
    )


def _report_frame_problem(message, fatal):
    request_id = last_host_request_id if last_host_request_id >= 1 else 1
    _protocol_error(request_id, -32006, message)
    if fatal:
        sys.exit(1)


def _read_line():
    line = STDIN.readline(max_frame_bytes + 1)
    if line == b"":
        return None
    if len(line) > max_frame_bytes:
        raise FrameError("host frame exceeds max_frame_bytes")
    if not line.endswith(b"\n"):
        raise FrameError("host frame is not newline terminated")
    return line[:-1]


def _decode_message(line):
    try:
        text = line.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise FrameError("host frame is not valid UTF-8: %s" % exc)
    try:
        message = json.loads(text)
    except Exception as exc:
        raise FrameError("invalid JSON protocol frame: %s" % exc)
    if not isinstance(message, dict):
        raise FrameError("protocol frame is not an object")
    if message.get("jsonrpc") != "2.0":
        raise FrameError("unsupported jsonrpc version")
    return message


def _emit_console(stream, text):
    if active_execute_id is None:
        return
    _write_frame(
        {
            "jsonrpc": "2.0",
            "method": "k.console",
            "params": {
                "execute_id": active_execute_id,
                "stream": stream,
                "text": text,
            },
        }
    )


def _captured_print(*args, **kwargs):
    for key in kwargs:
        if key not in ("sep", "end"):
            raise TypeError(
                "print() got an unexpected keyword argument %r" % (key,)
            )
    sep = kwargs.get("sep", " ")
    end = kwargs.get("end", "\n")
    if sep is None:
        sep = " "
    if end is None:
        end = "\n"
    if not isinstance(sep, str):
        raise TypeError("sep must be a string or None")
    if not isinstance(end, str):
        raise TypeError("end must be a string or None")
    text = sep.join(str(arg) for arg in args) + end
    _emit_console("stdout", text)


class _AttrDict(dict):
    """Plain-JSON mapping with attribute access for the language-natural view.

    Python examples use both ``r.payload`` and ``r["payload"]``; this keeps the
    response view a dict (so ``json``/``print`` behave naturally) while also
    supporting the attribute access used in the contract examples.
    """

    def __getattr__(self, name):
        try:
            return self[name]
        except KeyError:
            raise AttributeError(name)


def _wrap(value):
    if isinstance(value, dict):
        wrapped = _AttrDict()
        for key, item in value.items():
            wrapped[key] = _wrap(item)
        return wrapped
    if isinstance(value, list):
        return [_wrap(item) for item in value]
    return value


def _response_view(response):
    payload = response.get("payload")
    if not isinstance(payload, dict):
        payload = {}
    provenance = response.get("provenance")
    if not isinstance(provenance, dict):
        provenance = {}
    payload = _wrap(payload)
    provenance = _wrap(provenance)
    receipts = provenance.get("commands")
    if not isinstance(receipts, list):
        receipts = []
    return _AttrDict(
        {
            "ok": not bool(payload.get("error")),
            "verb": response.get("verb"),
            "payload": payload,
            "receipts": receipts,
            "token_estimate": response.get("token_estimate"),
            "estimate_method": response.get("estimate_method"),
            "budget": response.get("budget"),
            "truncated": response.get("truncated"),
            "provenance": provenance,
        }
    )


def _call_kernel(verb, args):
    global next_call_id, next_runner_request_id
    if active_execute_id is None:
        raise KernelCallError(
            "ProtocolError", -32006, "k.call outside an active execute"
        )
    if args is None:
        args = {}
    call_id = next_call_id
    next_call_id += 1
    request_id = next_runner_request_id
    next_runner_request_id += 1
    try:
        # Serialize first so a non-JSON value raises a model-visible TypeError
        # without a partially written frame.
        payload_text = json.dumps(args, ensure_ascii=False, separators=(",", ":"))
    except Exception as exc:
        raise TypeError("k.call arguments are not JSON-serializable: %s" % exc)
    frame = (
        '{"jsonrpc":"2.0","id":%d,"method":"k.call","params":'
        '{"execute_id":%d,"call_id":%d,"verb":%s,"args":%s}}'
        % (
            request_id,
            active_execute_id,
            call_id,
            json.dumps(verb),
            payload_text,
        )
    )
    STDOUT.write(frame.encode("utf-8") + b"\n")
    STDOUT.flush()

    while True:
        try:
            line = _read_line()
        except FrameError as exc:
            raise KernelCallError("ProtocolError", -32006, str(exc))
        if line is None:
            raise KernelCallError(
                "ProtocolError", -32006, "host closed the protocol while waiting for k.call"
            )
        try:
            message = _decode_message(line)
        except FrameError as exc:
            raise KernelCallError("ProtocolError", -32006, str(exc))
        if "id" not in message:
            # Notifications (reserved cancel) are ignored while waiting.
            continue
        message_id = message.get("id")
        if message_id != request_id:
            # A response for another request cannot occur on the contract
            # wire; ignore it rather than corrupt this call.
            continue
        if "error" in message:
            error = message.get("error")
            if not isinstance(error, dict):
                error = {}
            data = error.get("data")
            if not isinstance(data, dict):
                data = {}
            kernel_class = data.get("class")
            if not isinstance(kernel_class, str) or not kernel_class:
                kernel_class = "HostError"
            code = error.get("code")
            if not isinstance(code, int) or isinstance(code, bool):
                code = -32603
            msg = error.get("message")
            if not isinstance(msg, str):
                msg = "host error"
            raise KernelCallError(kernel_class, code, msg)
        result = message.get("result")
        response = result.get("response") if isinstance(result, dict) else None
        if not isinstance(response, dict):
            raise KernelCallError(
                "ProtocolError", -32006, "invalid k.call response"
            )
        return _response_view(response)


class KProxy:
    def call(self, verb, args=None):
        return _call_kernel(verb, args)

    def read(self, path, **opts):
        args = dict(opts)
        args["path"] = path
        return self.call("read", args)

    def write(self, path, content, **opts):
        args = dict(opts)
        args["path"] = path
        args["content"] = content
        return self.call("write", args)

    def patch(self, path, target, replacement, **opts):
        args = dict(opts)
        args["path"] = path
        args["target"] = target
        args["replacement"] = replacement
        return self.call("patch", args)

    def edit(self, path, **opts):
        args = dict(opts)
        args["path"] = path
        return self.call("edit", args)

    def exec(self, cmd, **opts):
        args = dict(opts)
        args["cmd"] = cmd
        return self.call("exec", args)

    def search(self, pattern, **opts):
        args = dict(opts)
        args["pattern"] = pattern
        return self.call("search", args)

    def status(self, **opts):
        return self.call("status", dict(opts))

    def audit_deliverables(self, path, **opts):
        args = dict(opts)
        args["path"] = path
        return self.call("audit_deliverables", args)


class _StaticChecker(ast.NodeVisitor):
    def visit_Import(self, node):
        raise ForbiddenConstructError("import statements are forbidden")

    def visit_ImportFrom(self, node):
        raise ForbiddenConstructError("import statements are forbidden")

    def visit_Attribute(self, node):
        if node.attr.startswith("__"):
            raise ForbiddenConstructError(
                "dunder access %r is forbidden" % node.attr
            )
        self.generic_visit(node)

    def visit_Name(self, node):
        if node.id.startswith("__") or node.id in FORBIDDEN_NAMES:
            raise ForbiddenConstructError("forbidden name %r" % node.id)


def _restricted_builtins():
    values = {}
    for name in ALLOWED_BUILTINS:
        values[name] = getattr(builtins, name)
    return values


def _run_model(source):
    try:
        tree = ast.parse(source, filename="<model>", mode="exec")
        _StaticChecker().visit(tree)
        code = compile(tree, "<model>", "exec")
        namespace = {
            "__builtins__": _restricted_builtins(),
            "k": KProxy(),
            "print": _captured_print,
            "KernelCallError": KernelCallError,
        }
        exec(code, namespace, namespace)
        return {"status": "ok", "error": None}
    except ForbiddenConstructError as exc:
        return {
            "status": "error",
            "error": {
                "class": "ForbiddenConstruct",
                "message": _truncate_utf8(str(exc), ERROR_MESSAGE_MAX_BYTES),
            },
        }
    except SyntaxError as exc:
        return {
            "status": "error",
            "error": {
                "class": "SyntaxError",
                "message": _truncate_utf8(str(exc), ERROR_MESSAGE_MAX_BYTES),
            },
        }
    except BaseException as exc:
        return {
            "status": "error",
            "error": {
                "class": type(exc).__name__,
                "message": _truncate_utf8(str(exc), ERROR_MESSAGE_MAX_BYTES),
            },
        }


def _handle_initialize(message):
    global initialized, max_frame_bytes, max_source_bytes
    request_id = message["id"]
    params = message.get("params")
    if not isinstance(params, dict):
        _protocol_error(request_id, -32602, "initialize params must be an object")
        return
    if params.get("protocol_version") != PROTOCOL_VERSION:
        _protocol_error(request_id, -32602, "initialize protocol_version mismatch")
        return
    if params.get("language") != "python":
        _protocol_error(request_id, -32602, "initialize language must be python")
        return
    limits = params.get("limits")
    if not isinstance(limits, dict):
        _protocol_error(request_id, -32602, "initialize limits must be an object")
        return
    frame_limit = limits.get("max_frame_bytes")
    if not isinstance(frame_limit, int) or isinstance(frame_limit, bool) or frame_limit < 1:
        _protocol_error(
            request_id, -32602, "initialize limits.max_frame_bytes must be a positive integer"
        )
        return
    source_limit = limits.get("max_source_bytes")
    if isinstance(source_limit, int) and not isinstance(source_limit, bool) and source_limit >= 1:
        max_source_bytes = source_limit
    max_frame_bytes = frame_limit
    initialized = True
    _write_frame(
        {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocol_version": PROTOCOL_VERSION,
                "language": "python",
                "runtime_version": sys.version.split()[0],
                "permission_model": False,
                "capabilities": ["k.call", "k.console"],
            },
        }
    )


def _handle_execute(message):
    global active_execute_id, next_call_id
    request_id = message["id"]
    if not initialized:
        _protocol_error(request_id, -32006, "execute before initialize")
        return
    if active_execute_id is not None:
        _protocol_error(request_id, -32006, "execute already in flight")
        return
    params = message.get("params")
    if not isinstance(params, dict):
        _protocol_error(request_id, -32602, "execute params must be an object")
        return
    execute_id = params.get("execute_id")
    if not isinstance(execute_id, int) or isinstance(execute_id, bool) or execute_id < 1:
        _protocol_error(request_id, -32602, "execute_id must be a positive integer")
        return
    source = params.get("source")
    if not isinstance(source, str):
        _protocol_error(request_id, -32602, "execute source must be a string")
        return
    if len(source.encode("utf-8")) > max_source_bytes:
        _write_frame(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "status": "error",
                    "error": {
                        "class": "SourceTooLarge",
                        "message": "source exceeds max_source_bytes",
                    },
                },
            }
        )
        return
    active_execute_id = execute_id
    next_call_id = 1
    try:
        result = _run_model(source)
    finally:
        active_execute_id = None
    _write_frame({"jsonrpc": "2.0", "id": request_id, "result": result})


def _handle_message(message):
    global last_host_request_id
    has_id = "id" in message
    if has_id:
        request_id = message.get("id")
        if not isinstance(request_id, int) or isinstance(request_id, bool) or request_id < 1:
            _report_frame_problem("JSON-RPC id must be a positive integer", False)
            return
        last_host_request_id = request_id
        if "method" in message:
            method = message.get("method")
            if method == "initialize":
                _handle_initialize(message)
            elif method == "execute":
                _handle_execute(message)
            elif method == "shutdown":
                _write_frame({"jsonrpc": "2.0", "id": request_id, "result": {}})
                sys.exit(0)
            elif method == "ping":
                _write_frame({"jsonrpc": "2.0", "id": request_id, "result": {}})
            else:
                _protocol_error(
                    request_id,
                    -32601,
                    "unknown method %s" % json.dumps(method),
                )
        else:
            # A stray response (e.g. late fire-and-forget k.call) is ignored;
            # the synchronous k.call reader consumes its own responses.
            return
        return
    method = message.get("method")
    if method == "cancel":
        return
    _report_frame_problem("unexpected notification method", False)


def main():
    while True:
        try:
            line = _read_line()
        except FrameError as exc:
            _report_frame_problem(str(exc), True)
            return
        if line is None:
            return
        try:
            message = _decode_message(line)
        except FrameError as exc:
            _report_frame_problem(str(exc), False)
            continue
        try:
            _handle_message(message)
        except SystemExit:
            raise
        except Exception as exc:
            # Internal runner failure: report a protocol error and terminate so
            # the host sees an honest failure rather than a hung step.
            request_id = last_host_request_id if last_host_request_id >= 1 else 1
            try:
                _protocol_error(request_id, -32603, str(exc))
            finally:
                sys.exit(1)


if __name__ == "__main__":
    try:
        main()
    except BrokenPipeError:
        sys.exit(0)
