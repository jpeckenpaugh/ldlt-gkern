import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

s = Sidecar(__file__, manifest=__import__("json").load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "manifest.json"))))

def on_invoke(rpc, params, req_id):
    return {"payload": {"available": True, "path": normalize_path(params), "status": ""}}

raise SystemExit(s.serve(on_invoke))
