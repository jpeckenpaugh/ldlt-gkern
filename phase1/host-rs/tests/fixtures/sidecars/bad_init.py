from _common import *
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    if method == "manifest":
        respond(mid, MANIFEST)
    elif method == "initialize":
        respond(mid, {"ok": True, "protocol_version": "gkh-adapter/0.9", "adapter_id": "test-sidecar"})
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
    else:
        respond(mid, {"ok": True, "adapter_id": "test-sidecar"})
