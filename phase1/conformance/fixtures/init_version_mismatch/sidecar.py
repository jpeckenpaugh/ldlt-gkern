import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

s = Sidecar(__file__)

def on_initialize(rpc, params):
    return {"ok": True, "protocol_version": "gkh-adapter/0.9", "adapter_id": s.adapter_id}

def on_invoke(rpc, params, req_id):
    return {"payload": {"available": True, "path": normalize_path(params), "status": ""}}

raise SystemExit(s.serve(on_invoke, on_initialize=on_initialize))
