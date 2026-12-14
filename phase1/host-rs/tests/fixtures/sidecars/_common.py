import json, sys

MANIFEST = {
    "protocol_version": "gkh-adapter/1.0",
    "adapter": {"id": "test-sidecar", "language": "python", "transport": "stdio-jsonrpc"},
    "verbs": {
        "git_status": {
            "summary": "test fixture git_status",
            "keywords": ["git", "status"],
            "input_schema": {
                "type": "object",
                "properties": {"path": {"type": "string", "minLength": 1, "default": "."}},
                "required": [],
                "additionalProperties": False,
            },
            "output_schema": {
                "type": "object",
                "properties": {
                    "available": {"type": "boolean"},
                    "path": {"type": "string"},
                    "status": {"type": "string"},
                },
                "required": ["available", "path", "status"],
                "additionalProperties": False,
            },
            "required_permissions": {"exec": [], "fs_read": [], "fs_write": [], "network": []},
        }
    },
    "requested_permissions": {"exec": [], "fs_read": [], "fs_write": [], "network": []},
    "limits": {"max_output_bytes": 1048576},
}

def send(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()

def read_msg():
    line = sys.stdin.readline()
    if not line:
        return None
    if not line.strip():
        return {}
    return json.loads(line)

def respond(id, result=None, error=None):
    msg = {"jsonrpc": "2.0", "id": id}
    if error is not None:
        msg["error"] = error
    else:
        msg["result"] = result
    send(msg)

def app_error(id, code, text=None):
    msg_text = code + ": " + (text or code.lower().replace("_", " "))
    respond(id, error={"code": -32000, "message": msg_text, "data": {"code": code}})

def host_exec(cb_id, params):
    send({"jsonrpc": "2.0", "id": cb_id, "method": "host/exec", "params": params})
    while True:
        msg = read_msg()
        if msg is None:
            sys.exit(0)
        if msg.get("id") == cb_id:
            return msg
