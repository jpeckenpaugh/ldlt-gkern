import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
from _common import Sidecar, RpcError, RawResponse, normalize_path

import time
s = Sidecar(__file__)

def on_invoke(rpc, params, req_id):
    time.sleep(5)
    return {"payload": {"available": True, "path": normalize_path(params), "status": ""}}

raise SystemExit(s.serve(on_invoke))
