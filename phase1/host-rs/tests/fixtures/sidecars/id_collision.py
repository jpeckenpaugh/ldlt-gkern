from _common import *
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    if method == "manifest":
        respond(mid, MANIFEST)
    elif method == "initialize":
        respond(mid, {"ok": True, "protocol_version": "gkh-adapter/1.0", "adapter_id": "test-sidecar"})
    elif method == "invoke":
        send({"jsonrpc": "2.0", "id": 5, "method": "host/exec", "params": {"argv": ["printf", "x"]}})
        # Keep process alive to ensure host kills it rather than hanging.
        import time
        time.sleep(5)
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
