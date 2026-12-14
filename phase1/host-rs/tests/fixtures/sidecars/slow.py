from _common import *
import time, os
if len(sys.argv) > 1:
    with open(sys.argv[1], "w") as f:
        f.write(str(os.getpid()))
        f.flush()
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
        time.sleep(5)
        respond(mid, {"payload": {"available": True, "path": ".", "status": "late"}})
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
