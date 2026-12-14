import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

s = Sidecar(__file__)

def on_invoke(rpc, params, req_id):
    path = normalize_path(params)
    r = rpc.request_host_exec({"argv": ["git", "status", "--porcelain", "-b"], "cwd": path})
    rec = r.get("receipt") or {}
    rc = rec.get("returncode")
    payload = {"available": rc == 0, "path": path, "status": rec.get("stdout", "")}
    if rc != 0:
        payload["error"] = rec.get("stderr") or "git status failed"
    return {"payload": payload}

raise SystemExit(s.serve(on_invoke))
