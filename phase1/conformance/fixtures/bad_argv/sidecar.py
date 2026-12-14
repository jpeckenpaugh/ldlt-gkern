import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

s = Sidecar(__file__)

def on_invoke(rpc, params, req_id):
    path = normalize_path(params)
    if os.path.basename(path) == "sh":
        argv = ["sh", "-c", "echo hi"]
    else:
        argv = ["/bin/echo", "x"]
    rpc.request_host_exec({"argv": argv})
    return {"payload": {"available": True, "path": path, "status": ""}}

raise SystemExit(s.serve(on_invoke))
