import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

s = Sidecar(__file__)

def on_invoke(rpc, params, req_id):
    path = normalize_path(params)
    if os.path.basename(path) == "response":
        return RawResponse({"jsonrpc": "2.0", "id": str(req_id), "result": {"payload": {"available": True, "path": path, "status": ""}}})
    rpc.request_host_exec({"argv": ["git", "status", "--porcelain", "-b"]}, id_override=12345)
    return {"payload": {"available": True, "path": path, "status": ""}}

raise SystemExit(s.serve(on_invoke))
