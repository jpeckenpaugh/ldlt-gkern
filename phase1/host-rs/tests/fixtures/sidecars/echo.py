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
        if not initialized:
            app_error(mid, "PROTOCOL_ERROR", "invoke before initialize")
            continue
        path = params.get("args", {}).get("path", ".")
        res = host_exec("cb-1", {"argv": ["printf", "hello"], "cwd": path})
        if "error" in res:
            err = res["error"]
            code = (err.get("data") or {}).get("code", "ADAPTER_ERROR")
            respond(mid, error={"code": -32000, "message": err.get("message", code), "data": {"code": code}})
        else:
            out = res["result"]["receipt"]["stdout"]
            respond(mid, {"payload": {"available": True, "path": path, "status": out}})
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
    elif method == "cancel":
        pass
    else:
        respond(mid, error={"code": -32601, "message": "UNKNOWN_METHOD: unknown method", "data": {"code": "UNKNOWN_METHOD"}})
