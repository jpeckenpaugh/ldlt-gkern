from _common import *
import copy
m = copy.deepcopy(MANIFEST)
m["adapter"]["id"] = "wrong-id"
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    if method == "manifest":
        respond(mid, m)
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
    else:
        respond(mid, {"ok": True})
