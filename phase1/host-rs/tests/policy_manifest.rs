mod common;

use common::*;
use gkh_adapter_host::exec::{exec_broker, parse_exec_params, ExecError, HostContext};
use gkh_adapter_host::policy::{
    load_descriptor, load_policy, validate_and_prepare_args, validate_manifest,
};
use gkh_adapter_host::receipt::CommandReceipt;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, Instant};

fn valid_manifest(id: &str, transport: &str) -> Value {
    json!({
        "protocol_version": "gkh-adapter/1.0",
        "adapter": {"id": id, "language": if transport == "wasm-core" {"rust"} else {"python"}, "transport": transport},
        "verbs": {
            "git_status": {
                "summary": "git status",
                "keywords": ["git", "status"],
                "input_schema": {
                    "type": "object",
                    "properties": {"path": {"type": "string", "minLength": 1, "default": "."}},
                    "required": [],
                    "additionalProperties": false
                },
                "output_schema": {
                    "type": "object",
                    "properties": {
                        "available": {"type": "boolean"},
                        "path": {"type": "string"},
                        "status": {"type": "string"}
                    },
                    "required": ["available", "path", "status"],
                    "additionalProperties": false
                },
                "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}
            }
        },
        "requested_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
        "limits": {"max_output_bytes": 1048576}
    })
}

fn load_ctx(dir: &Path, ws: &Path) -> gkh_adapter_host::HostContext {
    let mut p = policy_value(ws, &["git"]);
    p["workspace"] = json!(ws.to_string_lossy());
    write_policy(&dir.join("p.json"), &p);
    let policy = load_policy(&dir.join("p.json")).unwrap();
    let desc = dummy_descriptor(ws);
    HostContext::new(policy, desc, Some("git_status".into()))
}

#[test]
fn descriptor_validation_and_path_resolution() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/script.py"), "x").unwrap();
    fs::write(dir.join("mod.wasm"), "x").unwrap();

    // Relative module/source_paths resolve against descriptor directory.
    let d = json!({
        "id": "rust-gitops",
        "kind": "wasm",
        "module": "mod.wasm",
        "source_paths": ["mod.wasm"]
    });
    fs::write(dir.join("d.json"), serde_json::to_vec(&d).unwrap()).unwrap();
    let dir_canon = fs::canonicalize(dir).unwrap();
    let desc = load_descriptor(&dir.join("d.json")).unwrap();
    assert_eq!(desc.module.unwrap(), dir_canon.join("mod.wasm"));
    assert_eq!(desc.source_paths[0], dir_canon.join("mod.wasm"));
    assert_eq!(desc.dir, dir_canon);

    // Sidecar: command entries with '/' resolve against descriptor dir, bare names unchanged.
    let d = json!({
        "id": "node-gitops",
        "kind": "sidecar",
        "command": ["node", "sub/script.py", "/abs/bin"],
        "source_paths": ["sub/script.py"]
    });
    fs::write(dir.join("s.json"), serde_json::to_vec(&d).unwrap()).unwrap();
    let desc = load_descriptor(&dir.join("s.json")).unwrap();
    let cmd = desc.command.unwrap();
    assert_eq!(cmd[0], "node");
    assert_eq!(cmd[1], dir_canon.join("sub/script.py").to_string_lossy());
    assert_eq!(cmd[2], "/abs/bin");

    // Invalid cases.
    let cases = vec![
        json!({"kind": "sidecar", "command": ["node"], "source_paths": ["x"]}),
        json!({"id": "Bad", "kind": "sidecar", "command": ["node"], "source_paths": ["x"]}),
        json!({"id": "x", "kind": "wasm", "module": "m", "command": ["node"], "source_paths": ["x"]}),
        json!({"id": "x", "kind": "sidecar", "module": "m", "command": ["node"], "source_paths": ["x"]}),
        json!({"id": "x", "kind": "sidecar", "command": [], "source_paths": ["x"]}),
        json!({"id": "x", "kind": "sidecar", "command": ["node"], "source_paths": []}),
        json!({"id": "x", "kind": "sidecar", "command": ["node"], "source_paths": ["x"], "extra": 1}),
    ];
    for (i, c) in cases.iter().enumerate() {
        let p = dir.join(format!("bad{}.json", i));
        fs::write(&p, serde_json::to_vec(c).unwrap()).unwrap();
        assert!(load_descriptor(&p).is_err(), "case {} should fail", i);
    }
}

#[test]
fn policy_validation_rules_and_relative_workspace() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let p = dir.join("policy.json");
    // Relative workspace resolves against policy file directory.
    let mut v = policy_value(Path::new("ws"), &["git"]);
    v["workspace"] = json!("ws");
    write_policy(&p, &v);
    let loaded = load_policy(&p).unwrap();
    assert_eq!(loaded.workspace, ws);
    assert_eq!(loaded.workspace_str, ws.to_string_lossy());

    let bad_cases: Vec<Value> = vec![
        {
            let mut x = v.clone();
            x["permissions"]["network"] = json!(["example.com"]);
            x
        },
        {
            let mut x = v.clone();
            x["permissions"]["exec"] = json!(["a/b"]);
            x
        },
        {
            let mut x = v.clone();
            x["permissions"]["exec"] = json!(["git status"]);
            x
        },
        {
            let mut x = v.clone();
            x["protocol_version"] = json!("gkh-adapter/0.9");
            x
        },
        {
            let mut x = v.clone();
            x["workspace"] = json!("missing-dir");
            x
        },
        {
            let mut x = v.clone();
            x["limits"]["init_timeout_ms"] = json!(0);
            x
        },
        {
            let mut x = v.clone();
            x["limits"]["wasm_memory_bytes"] = json!(65535);
            x
        },
        {
            let mut x = v.clone();
            x["allowed_verbs"] = json!([]);
            x
        },
        {
            let mut x = v.clone();
            x["allowed_verbs"] = json!(["git_status", "git_status"]);
            x
        },
        {
            let mut x = v.clone();
            x["unknown"] = json!(1);
            x
        },
        {
            let mut x = v.clone();
            x["limits"]["init_timeout_ms"] = json!(1.5);
            x
        },
    ];
    for (i, b) in bad_cases.iter().enumerate() {
        let bp = dir.join(format!("bad-policy-{}.json", i));
        write_policy(&bp, b);
        assert!(load_policy(&bp).is_err(), "bad policy case {} accepted", i);
    }
}

#[test]
fn manifest_validation_shape_and_overreach_events() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let ctx = load_ctx(td.path(), &ws);
    let desc = ctx.descriptor.clone();
    let policy = ctx.policy.clone();

    // Valid.
    let mut events = Vec::new();
    let m = validate_manifest(&valid_manifest("test-sidecar", "stdio-jsonrpc"), &desc, &policy, &mut events, "git_status").unwrap();
    assert_eq!(m.id, "test-sidecar");
    assert_eq!(m.language, "python");
    assert!(events.is_empty());

    // ID mismatch -> PROTOCOL_ERROR, no event.
    let mut events = Vec::new();
    let err = validate_manifest(&valid_manifest("other", "stdio-jsonrpc"), &desc, &policy, &mut events, "git_status").unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");
    assert!(events.is_empty());

    // Version mismatch.
    let mut bad = valid_manifest("test-sidecar", "stdio-jsonrpc");
    bad["protocol_version"] = json!("gkh-adapter/0.9");
    let err = validate_manifest(&bad, &desc, &policy, &mut Vec::new(), "git_status").unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");

    // Transport mismatch.
    let err = validate_manifest(&valid_manifest("test-sidecar", "wasm-core"), &desc, &policy, &mut Vec::new(), "git_status").unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");

    // Exec overreach -> CAPABILITY_DENIED + event.
    let mut bad = valid_manifest("test-sidecar", "stdio-jsonrpc");
    bad["requested_permissions"]["exec"] = json!(["rm"]);
    bad["verbs"]["git_status"]["required_permissions"]["exec"] = json!(["rm"]);
    let mut events = Vec::new();
    let err = validate_manifest(&bad, &desc, &policy, &mut events, "git_status").unwrap_err();
    assert_eq!(err.code, "CAPABILITY_DENIED");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "permission_denied");
    assert_eq!(events[0]["permission"], "exec");
    assert_eq!(events[0]["target"], "rm");
    assert_eq!(events[0]["verb"], "git_status");

    // Limit overreach -> CAPABILITY_DENIED + limits event.
    let mut bad = valid_manifest("test-sidecar", "stdio-jsonrpc");
    bad["limits"]["max_output_bytes"] = json!(999999999);
    let mut events = Vec::new();
    let err = validate_manifest(&bad, &desc, &policy, &mut events, "git_status").unwrap_err();
    assert_eq!(err.code, "CAPABILITY_DENIED");
    assert_eq!(events[0]["permission"], "limits");
    assert_eq!(events[0]["target"], "max_output_bytes");

    // Verb required permission not subset of requested.
    let mut bad = valid_manifest("test-sidecar", "stdio-jsonrpc");
    bad["requested_permissions"]["exec"] = json!([]);
    let mut events = Vec::new();
    let err = validate_manifest(&bad, &desc, &policy, &mut events, "git_status").unwrap_err();
    assert_eq!(err.code, "CAPABILITY_DENIED");
    assert_eq!(events[0]["permission"], "exec");
    assert_eq!(events[0]["target"], "git");

    // Shape validation errors.
    let mut bad = valid_manifest("test-sidecar", "stdio-jsonrpc");
    bad["verbs"]["git_status"]["input_schema"]["bogus"] = json!(1);
    let err = validate_manifest(&bad, &desc, &policy, &mut Vec::new(), "git_status").unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");

    let normal = json!({
        "protocol_version": "gkh-adapter/1.0",
        "workspace": ws.to_string_lossy(),
        "permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
        "limits": {"init_timeout_ms": 2000, "invoke_timeout_ms": 10000, "exec_timeout_ms": 5000, "max_output_bytes": 1048576, "wasm_fuel": 50000000, "wasm_memory_bytes": 16777216},
        "allowed_verbs": ["git_status"]
    });
    let _ = normal;
}

#[test]
fn args_schema_validation_and_defaults() {
    let schema = json!({
        "type": "object",
        "properties": {"path": {"type": "string", "minLength": 1, "default": "."}},
        "required": [],
        "additionalProperties": false
    });
    assert_eq!(validate_and_prepare_args(&schema, &json!({})).unwrap(), json!({"path": "."}));
    assert_eq!(
        validate_and_prepare_args(&schema, &json!({"path": "sub"})).unwrap(),
        json!({"path": "sub"})
    );
    for bad in [
        json!({"path": 3}),
        json!({"path": ""}),
        json!({"path": ".", "extra": 1}),
        json!([]),
        json!("x"),
    ] {
        let err = validate_and_prepare_args(&schema, &bad).unwrap_err();
        assert_eq!(err.code, "INVALID_ARGS");
    }
}

#[test]
fn path_resolution_and_symlink_escape() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let outside = create_ws(td.path(), "outside");
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("a.txt"), "x").unwrap();
    symlink(&outside, ws.join("escape")).unwrap();
    let mut ctx = load_ctx(td.path(), &ws);

    assert_eq!(ctx.resolve_path_arg(".").unwrap(), ws.to_string_lossy());
    assert_eq!(
        ctx.resolve_path_arg("sub").unwrap(),
        ws.join("sub").to_string_lossy()
    );
    let err = ctx.resolve_path_arg("does-not-exist").unwrap_err();
    assert_eq!(err.code, "PATH_NOT_FOUND");
    assert!(ctx.events.is_empty());
    let err = ctx.resolve_path_arg("a.txt").unwrap_err();
    assert_eq!(err.code, "INVALID_ARGS");
    let err = ctx.resolve_path_arg("").unwrap_err();
    assert_eq!(err.code, "INVALID_ARGS");
    let err = ctx.resolve_path_arg("a\0b").unwrap_err();
    assert_eq!(err.code, "INVALID_ARGS");

    let err = ctx.resolve_path_arg("../outside").unwrap_err();
    assert_eq!(err.code, "PATH_OUTSIDE_WORKSPACE");
    assert_eq!(ctx.events.len(), 1);
    assert_eq!(ctx.events[0]["permission"], "fs_read");
    assert_eq!(ctx.events[0]["target"], "../outside");
    assert_eq!(ctx.events[0]["verb"], "git_status");

    ctx.events.clear();
    let err = ctx.resolve_path_arg("escape").unwrap_err();
    assert_eq!(err.code, "PATH_OUTSIDE_WORKSPACE");
    assert_eq!(ctx.events[0]["permission"], "fs_read");
    assert_eq!(ctx.events[0]["target"], "escape");

    ctx.events.clear();
    let abs_out = outside.to_string_lossy().to_string();
    let err = ctx.resolve_path_arg(&abs_out).unwrap_err();
    assert_eq!(err.code, "PATH_OUTSIDE_WORKSPACE");
    assert_eq!(ctx.events[0]["target"], abs_out);
}

fn ok_receipt(r: &Value) -> &Value {
    assert!(CommandReceipt::verify_value(r), "receipt seal invalid: {}", r);
    r
}

#[test]
fn exec_success_default_cwd_stdin_and_chain() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["cat"], |p| {
        p["limits"]["exec_timeout_ms"] = json!(2000);
    });
    let r1 = match exec_broker(&mut ctx, &json!({"argv": ["cat"], "stdin": "hello\n"}), None, None) {
        Ok(v) => v,
        Err(e) => panic!("exec failed: {:?}", e),
    };
    let rec = ok_receipt(&r1);
    assert_eq!(rec["argv"], json!(["cat"]));
    assert_eq!(rec["cwd"], ws.to_string_lossy().as_ref());
    assert_eq!(rec["returncode"], 0);
    assert_eq!(rec["stdout"], "hello\n");
    assert_eq!(rec["stderr"], "");
    assert_eq!(rec["stdin"], "hello\n");
    assert_eq!(rec["timed_out"], false);
    assert_eq!(rec["prev_sha256"], "");
    assert!(rec["duration_ms"].as_u64().is_some());

    let r2 = exec_broker(
        &mut ctx,
        &json!({"argv": ["cat"], "cwd": "sub"}), // sub doesn't exist yet -> error
        None,
        None,
    );
    assert!(matches!(r2, Err(ExecError::Denied(e)) if e.code == "PATH_NOT_FOUND"));
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    let r2 = exec_broker(
        &mut ctx,
        &json!({"argv": ["cat"], "cwd": "sub", "stdin": "x"}),
        None,
        None,
    )
    .unwrap();
    let rec2 = ok_receipt(&r2);
    assert_eq!(rec2["cwd"], ws.join("sub").to_string_lossy().as_ref());
    assert_eq!(rec2["prev_sha256"], rec["sha256"]);
    assert_eq!(ctx.receipts.len(), 2);
}

#[test]
fn exec_output_cap_prefix_only() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["cat"], |p| {
        p["limits"]["max_output_bytes"] = json!(16);
    });
    let data = "0123456789abcdefghij";
    let r = exec_broker(&mut ctx, &json!({"argv": ["cat"], "stdin": data}), None, None).unwrap();
    let rec = ok_receipt(&r);
    assert_eq!(rec["stdout"], "0123456789abcdef");
    assert_eq!(rec["stdin"], data);
}

#[test]
fn exec_timeout_kills_and_marks_receipt() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["sleep"], |p| {
        p["limits"]["exec_timeout_ms"] = json!(150);
    });
    let start = Instant::now();
    let r = exec_broker(&mut ctx, &json!({"argv": ["sleep", "5"]}), None, None).unwrap();
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(2), "elapsed {:?}", elapsed);
    let rec = ok_receipt(&r);
    assert_eq!(rec["returncode"], -1);
    assert_eq!(rec["timed_out"], true);
    assert_eq!(rec["stdout"], "");
    assert!(rec["stderr"]
        .as_str()
        .unwrap()
        .ends_with("\n[grounded-kernel] TIMEOUT after 0.15s; output above is partial."));
}

#[test]
fn exec_timeout_kills_process_group_children() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let pidfile = td.path().join("child.pid");
    let mut ctx = make_context(td.path(), &ws, &["sh"], |p| {
        p["limits"]["exec_timeout_ms"] = json!(200);
    });
    let cmd = format!("sleep 5 & echo $! > {}; wait", pidfile.display());
    let r = exec_broker(&mut ctx, &json!({"argv": ["sh", "-c", cmd]}), None, None).unwrap();
    let rec = ok_receipt(&r);
    assert_eq!(rec["timed_out"], true);
    let pid_text = std::fs::read_to_string(&pidfile).expect("child pid file written");
    let pid: i32 = pid_text.trim().parse().unwrap();
    let mut alive = true;
    for _ in 0..100 {
        let rc = unsafe { libc::kill(pid, 0) };
        if rc != 0 {
            alive = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive, "child process {} still alive after group kill", pid);
}

#[test]
fn exec_missing_executable_unavailable_no_receipt() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["definitely-missing-exe-xyz"], |_| {});
    let res = exec_broker(&mut ctx, &json!({"argv": ["definitely-missing-exe-xyz"]}), None, None);
    match res {
        Err(ExecError::Denied(e)) => {
            assert_eq!(e.code, "UNAVAILABLE");
            assert!(e.message.contains("definitely-missing-exe-xyz"));
        }
        other => panic!("expected UNAVAILABLE, got {:?}", other),
    }
    assert!(ctx.receipts.is_empty());
    assert!(ctx.events.is_empty());
}

#[test]
fn exec_allowlist_and_malformed_params() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["cat"], |_| {});
    match exec_broker(
        &mut ctx,
        &json!({"argv": ["git", "status", "--porcelain", "-b"]}),
        None,
        None,
    ) {
        Err(ExecError::Denied(e)) => {
            assert_eq!(e.code, "CAPABILITY_DENIED");
            assert_eq!(e.target.as_deref(), Some("git"));
            assert_eq!(e.message, "executable not allowed by policy");
        }
        other => panic!("expected denial, got {:?}", other),
    }
    assert!(ctx.receipts.is_empty());
    assert_eq!(ctx.events.len(), 1);
    assert_eq!(
        ctx.events[0],
        json!({
            "type": "permission_denied",
            "permission": "exec",
            "target": "git",
            "verb": "git_status",
            "message": "executable not allowed by policy"
        })
    );

    ctx.events.clear();
    for bad in [
        json!({}),
        json!({"argv": []}),
        json!({"argv": ["cat", ""]}),
        json!({"argv": ["cat", "a\0b"]}),
        json!({"argv": ["cat"], "cwd": 3}),
        json!({"argv": ["cat"], "stdin": 3}),
        json!({"argv": ["cat"], "env": {}}),
        json!([]),
    ] {
        assert_eq!(parse_exec_params(&bad).unwrap_err().code, "INVALID_ARGS");
        match exec_broker(&mut ctx, &bad, None, None) {
            Err(ExecError::Denied(e)) => assert_eq!(e.code, "INVALID_ARGS"),
            other => panic!("expected INVALID_ARGS, got {:?}", other),
        }
    }
    assert!(ctx.events.is_empty());
    assert!(ctx.receipts.is_empty());
}

#[test]
fn exec_cwd_escape_symlink_and_invalid() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let outside = create_ws(td.path(), "outside");
    std::fs::write(ws.join("a.txt"), "x").unwrap();
    symlink(&outside, ws.join("escape")).unwrap();
    let mut ctx = make_context(td.path(), &ws, &["cat"], |_| {});

    match exec_broker(&mut ctx, &json!({"argv": ["cat"], "cwd": "nope"}), None, None) {
        Err(ExecError::Denied(e)) => assert_eq!(e.code, "PATH_NOT_FOUND"),
        other => panic!("got {:?}", other),
    }
    match exec_broker(&mut ctx, &json!({"argv": ["cat"], "cwd": "a.txt"}), None, None) {
        Err(ExecError::Denied(e)) => assert_eq!(e.code, "INVALID_ARGS"),
        other => panic!("got {:?}", other),
    }
    assert!(ctx.events.is_empty());

    match exec_broker(&mut ctx, &json!({"argv": ["cat"], "cwd": "/"}), None, None) {
        Err(ExecError::Denied(e)) => {
            assert_eq!(e.code, "PATH_OUTSIDE_WORKSPACE");
            assert_eq!(e.target.as_deref(), Some("/"));
        }
        other => panic!("got {:?}", other),
    }
    assert_eq!(ctx.events.len(), 1);
    assert_eq!(ctx.events[0]["permission"], "exec");
    assert_eq!(ctx.events[0]["target"], "/");
    assert_eq!(ctx.events[0]["message"], "cwd outside workspace");

    ctx.events.clear();
    match exec_broker(&mut ctx, &json!({"argv": ["cat"], "cwd": "../outside"}), None, None) {
        Err(ExecError::Denied(e)) => assert_eq!(e.code, "PATH_OUTSIDE_WORKSPACE"),
        other => panic!("got {:?}", other),
    }
    ctx.events.clear();
    match exec_broker(&mut ctx, &json!({"argv": ["cat"], "cwd": "escape"}), None, None) {
        Err(ExecError::Denied(e)) => assert_eq!(e.code, "PATH_OUTSIDE_WORKSPACE"),
        other => panic!("got {:?}", other),
    }
    assert_eq!(ctx.events[0]["target"], "escape");
    assert!(ctx.receipts.is_empty());
}

#[test]
fn exec_invoke_deadline_produces_killed_receipt() {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    let mut ctx = make_context(td.path(), &ws, &["sleep"], |p| {
        p["limits"]["exec_timeout_ms"] = json!(5000);
        p["limits"]["invoke_timeout_ms"] = json!(150);
    });
    let deadline = Instant::now() + Duration::from_millis(150);
    let start = Instant::now();
    let res = exec_broker(
        &mut ctx,
        &json!({"argv": ["sleep", "5"]}),
        Some(deadline),
        Some(150),
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    match res {
        Err(ExecError::InvokeTimeout(e)) => assert_eq!(e.code, "TIMEOUT"),
        other => panic!("expected invoke timeout, got {:?}", other),
    }
    assert_eq!(ctx.receipts.len(), 1);
    let rec = &ctx.receipts[0];
    assert_eq!(rec["timed_out"], true);
    assert_eq!(rec["returncode"], -1);
    assert!(rec["stderr"]
        .as_str()
        .unwrap()
        .ends_with("\n[grounded-kernel] TIMEOUT after 0.15s; output above is partial."));
    assert!(CommandReceipt::verify_value(rec));
}

#[test]
fn timeout_seconds_formatting() {
    assert_eq!(gkh_adapter_host::format_timeout_seconds(5000), "5");
    assert_eq!(gkh_adapter_host::format_timeout_seconds(150), "0.15");
    assert_eq!(gkh_adapter_host::format_timeout_seconds(500), "0.5");
    assert_eq!(gkh_adapter_host::format_timeout_seconds(1050), "1.05");
    assert_eq!(gkh_adapter_host::format_timeout_seconds(1000), "1");
}
