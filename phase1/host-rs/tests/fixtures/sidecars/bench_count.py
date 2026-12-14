from _common import *
logpath = sys.argv[1] if len(sys.argv) > 1 else None
def log(event):
    if logpath:
        with open(logpath, "a") as f:
            f.write(event + "\n")
            f.flush()
log("start")
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    params = msg.get("params") or {}
    log(method)
    if method == "manifest":
        respond(mid, MANIFEST)
    elif method == "initialize":
        respond(mid, {"ok": True, "protocol_version": "gkh-adapter/1.0", "adapter_id": "test-sidecar"})
    elif method == "health":
        respond(mid, {"ok": True, "adapter_id": "test-sidecar"})
    elif method == "invoke":
        path = params.get("args", {}).get("path", ".")
        respond(mid, {"payload": {"available": True, "path": path, "status": "ok"}})
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
