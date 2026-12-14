from _common import *
sys.stdout.write("hello\n")
sys.stdout.flush()
for msg in iter(read_msg, None):
    if not msg or "method" not in msg:
        continue
    method = msg["method"]
    mid = msg.get("id")
    if method == "manifest":
        respond(mid, MANIFEST)
    elif method == "shutdown":
        respond(mid, {"ok": True})
        break
