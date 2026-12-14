from _common import *
initialized = False
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "manifest":
        respond(mid, MANIFEST)
    elif method == "initialize":
        initialized = True
        respond(mid, {"ok": True, "protocol_version": "gkh-adapter/1.0", "adapter_id": "test-sidecar"})
    elif method == "health":
        respond(mid, {"ok": True, "adapter_id": "test-sidecar"})
    elif method == "invoke":
        path = params.get("args", {}).get("path", ".")
        r1 = host_exec("cb-1", {"argv": ["printf", "one"], "cwd": path})
        if "error" in r1:
            err = r1["error"]
            code = (err.get("data") or {}).get("code", "ADAPTER_ERROR")
            respond(mid, error={"code": -32000, "message": err.get("message", code), "data": {"code": code}})
            continue
        r2 = host_exec("cb-2", {"argv": ["printf", "two"], "cwd": path, "stdin": "ignored"})
        if "error" in r2:
            err = r2["error"]
            code = (err.get("data") or {}).get("code", "ADAPTER_ERROR")
            respond(mid, error={"code": -32000, "message": err.get("message", code), "data": {"code": code}})
            continue
        o1 = r1["result"]["receipt"]["stdout"]
        o2 = r2["result"]["receipt"]["stdout"]
        respond(mid, {"payload": {"available": True, "path": path, "status": o1, "second": o2}})
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
    else:
        respond(mid, error={"code": -32601, "message": "UNKNOWN_METHOD: unknown method", "data": {"code": "UNKNOWN_METHOD"}})
