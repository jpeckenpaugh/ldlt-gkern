import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path, append_log

s = Sidecar(__file__)

def on_invoke(rpc, params, req_id):
    path = normalize_path(params)
    r1 = rpc.request_host_exec({"argv": ["git", "status", "--porcelain", "-b"], "cwd": path})
    rec1 = r1.get("receipt") or {}
    r2 = rpc.request_host_exec({"argv": ["git", "status", "--porcelain", "-b"], "cwd": path})
    rec2 = r2.get("receipt") or {}
    append_log("GKH_FIXTURE_CALL_LOG", "PAIR|%s|%s|%s|%s" % (
        rec1.get("prev_sha256", ""), rec1.get("sha256", ""),
        rec2.get("prev_sha256", ""), rec2.get("sha256", "")))
    return {"payload": {"available": True, "status": rec1.get("stdout", ""), "second_available": rec2.get("returncode") == 0}}

raise SystemExit(s.serve(on_invoke))
