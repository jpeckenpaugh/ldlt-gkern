const MANIFEST: &str = r#"{
  "protocol_version": "gkh-adapter/1.0",
  "adapter": {"id": "test-wasm", "language": "rust", "transport": "wasm-core"},
  "verbs": {
    "git_status": {
      "summary": "git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace",
      "keywords": ["git", "status", "repository", "working tree", "branch", "dirty", "changes"],
      "input_schema": {
        "type": "object",
        "properties": {
          "path": {"type": "string", "minLength": 1, "default": ".", "description": "Directory inside the workspace to run git status in."}
        },
        "required": [],
        "additionalProperties": false
      },
      "output_schema": {
        "type": "object",
        "properties": {
          "available": {"type": "boolean"},
          "path": {"type": "string"},
          "status": {"type": "string"},
          "error": {"type": "string"}
        },
        "required": ["available", "path", "status"],
        "additionalProperties": false
      },
      "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}
    }
  },
  "requested_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
  "limits": {"max_output_bytes": 1048576}
}"#;
const INIT: &str = r#"{"ok":true,"protocol_version":"gkh-adapter/1.0","adapter_id":"test-wasm"}"#;
