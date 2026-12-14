mod common;

use common::*;
use gkh_adapter_host::engine::{perform_discover, perform_invoke, AdapterSession};
use gkh_adapter_host::exec::HostContext;
use gkh_adapter_host::policy::{load_descriptor, load_policy};
use gkh_adapter_host::receipt::{canonical_json_string, CommandReceipt};
use gkh_adapter_host::sidecar::SidecarClient;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn sidecar_env(
    td: &tempfile::TempDir,
    script: &str,
    extra_args: &[&str],
    exec: &[&str],
    patch: impl FnOnce(&mut Value),
) -> (gkh_adapter_host::Descriptor, gkh_adapter_host::Policy, Value) {
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc_path = write_sidecar_descriptor(dir, script, extra_args);
    let desc = load_descriptor(&desc_path).unwrap();
    let policy_val = write_policy_with(&ws, exec, patch);
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_val);
    let policy = load_policy(&policy_path).unwrap();
    (desc, policy, json!({"path": "."}))
}

fn assert_valid_receipts(env: &Value, expected_chain_len: usize) {
    let cmds = env["provenance"]["commands"].as_array().unwrap();
    assert_eq!(cmds.len(), expected_chain_len);
    for (i, r) in cmds.iter().enumerate() {
        assert!(CommandReceipt::verify_value(r), "invalid receipt {}", r);
        if i == 0 {
            assert_eq!(r["prev_sha256"], "");
        } else {
            assert_eq!(r["prev_sha256"], cmds[i - 1]["sha256"]);
        }
    }
}

#[test]
fn sidecar_invoke_callback_success_and_receipt() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "echo.py", &[], &["printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["ok"], true, "env={}", env);
    assert!(env.get("error").is_none());
    let payload = &env["payload"];
    assert_eq!(payload["available"], true);
    assert_eq!(payload["status"], "hello");
    assert_eq!(env["provenance"]["events"], json!([]));
    assert_valid_receipts(&env, 1);
    let rec = &env["provenance"]["commands"][0];
    assert_eq!(rec["argv"], json!(["printf", "hello"]));
    assert_eq!(rec["cwd"], payload["path"]);
    assert_eq!(rec["stdout"], "hello");
    assert_eq!(rec["stderr"], "");
    assert_eq!(rec["stdin"], "");
    assert_eq!(rec["returncode"], 0);
    assert_eq!(env["provenance"]["adapter"]["kind"], "sidecar");
    assert_eq!(env["provenance"]["adapter"]["language"], "python");
    assert_eq!(env["provenance"]["adapter"]["transport"], "stdio-jsonrpc");
    assert_eq!(env["token_estimate"], gkh_adapter_host::estimate(payload));
}

#[test]
fn sidecar_callback_denial_propagates_error_and_event() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "echo.py", &[], &[], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["ok"], false);
    assert!(env.get("payload").is_none());
    assert_eq!(env["error"]["code"], "CAPABILITY_DENIED");
    assert_eq!(env["error"]["target"], "printf");
    assert_eq!(env["provenance"]["commands"], json!([]));
    let events = env["provenance"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "permission_denied");
    assert_eq!(events[0]["permission"], "exec");
    assert_eq!(events[0]["target"], "printf");
    assert_eq!(events[0]["verb"], "git_status");
    assert_eq!(events[0]["message"], "executable not allowed by policy");
}

#[test]
fn sidecar_two_exec_receipt_chain() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "two_exec.py", &[], &["printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["ok"], true, "env={}", env);
    assert_eq!(env["payload"]["status"], "one");
    assert_eq!(env["payload"]["second"], "two");
    assert_valid_receipts(&env, 2);
    let cmds = env["provenance"]["commands"].as_array().unwrap();
    assert_eq!(cmds[0]["argv"], json!(["printf", "one"]));
    assert_eq!(cmds[1]["argv"], json!(["printf", "two"]));
    assert_eq!(cmds[1]["stdin"], "ignored");
    assert_eq!(cmds[1]["prev_sha256"], cmds[0]["sha256"]);
}

#[test]
fn sidecar_manifest_errors_and_init_error() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "bad_id.py", &[], &["printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["error"]["code"], "PROTOCOL_ERROR");
    assert_eq!(env["provenance"]["commands"], json!([]));

    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "bad_init.py", &[], &["printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["error"]["code"], "PROTOCOL_ERROR");
    assert_eq!(env["provenance"]["commands"], json!([]));
}

#[test]
fn sidecar_stdout_purity_protocol_error() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "stdout_purity.py", &[], &["printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["error"]["code"], "PROTOCOL_ERROR");
    assert_eq!(env["provenance"]["commands"], json!([]));
}

#[test]
fn sidecar_id_collision_protocol_error_no_hang() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "id_collision.py", &[], &["printf"], |_| {});
    let start = Instant::now();
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(env["error"]["code"], "PROTOCOL_ERROR");
}

#[test]
fn sidecar_exit_mid_invoke_protocol_error() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = sidecar_env(&td, "exit_mid_invoke.py", &[], &["printf"], |_| {});
    let start = Instant::now();
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(env["error"]["code"], "PROTOCOL_ERROR");
}

#[test]
fn sidecar_invoke_timeout_kills_process() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let pidfile = dir.join("sidecar.pid");
    let pid_arg = pidfile.to_string_lossy().to_string();
    let (desc, policy, args) = sidecar_env(
        &td,
        "slow.py",
        &[&pid_arg],
        &["printf"],
        |p| {
            p["limits"]["invoke_timeout_ms"] = json!(250);
            p["limits"]["exec_timeout_ms"] = json!(250);
        },
    );
    let start = Instant::now();
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(env["error"]["code"], "TIMEOUT");
    assert_eq!(env["provenance"]["commands"], json!([]));
    let pid_text = std::fs::read_to_string(&pidfile).expect("pidfile written by slow sidecar");
    let pid: i32 = pid_text.trim().parse().unwrap();
    let mut alive = true;
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } != 0 {
            alive = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive, "sidecar pid {} still alive after timeout", pid);
}

#[test]
fn sidecar_lifecycle_before_init_unknown_method_shutdown() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc_path = write_sidecar_descriptor(dir, "echo.py", &[]);
    let desc = load_descriptor(&desc_path).unwrap();
    let policy_val = write_policy_with(&ws, &["printf"], |_| {});
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_val);
    let policy = load_policy(&policy_path).unwrap();
    let mut ctx = HostContext::new(policy, desc.clone(), Some("git_status".into()));
    let mut client = SidecarClient::spawn(&desc).unwrap();

    // invoke before initialize -> adapter JSON-RPC error PROTOCOL_ERROR.
    let req = json!({
        "protocol_version": "gkh-adapter/1.0",
        "verb": "git_status",
        "args": {"path": ws.to_string_lossy()},
        "budget": 400
    });
    let err = client.request("invoke", req, 1000, &mut ctx).unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");

    let manifest = client.request("manifest", json!({}), 1000, &mut ctx).unwrap();
    assert_eq!(manifest["adapter"]["id"], "test-sidecar");
    let init = client
        .request("initialize", json!({}), 1000, &mut ctx)
        .unwrap();
    assert_eq!(init["ok"], true);
    let health = client.request("health", json!({}), 1000, &mut ctx).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["adapter_id"], "test-sidecar");

    let err = client.request("bogus_method", json!({}), 1000, &mut ctx).unwrap_err();
    assert_eq!(err.code, "PROTOCOL_ERROR");

    let start = Instant::now();
    let dur = client.shutdown(&mut ctx);
    assert!(dur < Duration::from_millis(250), "shutdown took {:?}", dur);
    assert!(!client.is_alive());
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
fn sidecar_session_health_and_shutdown_exit() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, _args) = sidecar_env(&td, "echo.py", &[], &["printf"], |_| {});
    let mut session = AdapterSession::start(desc, policy, Some("git_status".into())).unwrap();
    let manifest = session.manifest_raw().unwrap();
    assert_eq!(manifest["adapter"]["id"], "test-sidecar");
    session.initialize().unwrap();
    let health = session.health().unwrap();
    assert_eq!(health, json!({"ok": true, "adapter_id": "test-sidecar"}));
    let dur = session.shutdown();
    assert!(dur < Duration::from_millis(250), "shutdown dur {:?}", dur);
}

fn wasm_env(
    td: &tempfile::TempDir,
    wasm: &str,
    exec: &[&str],
    patch: impl FnOnce(&mut Value),
) -> (gkh_adapter_host::Descriptor, gkh_adapter_host::Policy, Value) {
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc_path = write_wasm_descriptor(dir, wasm, "test-wasm");
    let desc = load_descriptor(&desc_path).unwrap();
    let policy_val = write_policy_with(&ws, exec, patch);
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_val);
    let policy = load_policy(&policy_path).unwrap();
    (desc, policy, json!({"path": "."}))
}

#[test]
fn wasm_basic_invoke_and_discover() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = wasm_env(&td, "basic.wasm", &["git"], |_| {});
    let env = perform_invoke(desc.clone(), policy.clone(), "git_status".into(), args.clone(), 400);
    assert_eq!(env["ok"], true, "env={}", env);
    assert_eq!(env["payload"]["status"], "builtin-ok");
    assert_eq!(env["provenance"]["commands"], json!([]));
    assert_eq!(env["provenance"]["events"], json!([]));
    assert_eq!(env["provenance"]["adapter"]["kind"], "wasm");
    assert_eq!(env["provenance"]["adapter"]["language"], "rust");
    assert_eq!(env["provenance"]["adapter"]["transport"], "wasm-core");
    assert_eq!(env["token_estimate"], gkh_adapter_host::estimate(&env["payload"]));

    let catalog = perform_discover(desc, policy, None);
    assert_eq!(catalog["adapter_id"], "test-wasm");
    assert_eq!(catalog["filtered"], false);
    assert_eq!(catalog["verbs"].as_array().unwrap().len(), 1);
    let mut without = catalog.clone();
    without.as_object_mut().unwrap().remove("token_estimate");
    assert_eq!(catalog["token_estimate"], gkh_adapter_host::estimate(&without));
}

#[test]
fn wasm_unknown_verb_and_invalid_args() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, _) = wasm_env(&td, "basic.wasm", &["git"], |_| {});
    let env = perform_invoke(desc.clone(), policy.clone(), "nope".into(), json!({}), 400);
    assert_eq!(env["error"]["code"], "UNKNOWN_VERB");
    assert_eq!(env["verb"], "nope");
    let env = perform_invoke(desc.clone(), policy.clone(), "git_status".into(), json!({"path": 3}), 400);
    assert_eq!(env["error"]["code"], "INVALID_ARGS");
    let env = perform_invoke(desc.clone(), policy.clone(), "git_status".into(), json!({"path": "../nope"}), 400);
    assert_eq!(env["error"]["code"], "PATH_NOT_FOUND");
}

#[test]
fn wasm_forbidden_import_adapter_error() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = wasm_env(&td, "forbidden_import.wasm", &["git"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["error"]["code"], "ADAPTER_ERROR");
    let msg = env["error"]["message"].as_str().unwrap();
    assert!(msg.contains("wasi_snapshot_preview1"), "msg={}", msg);
    assert!(msg.contains("fd_write"), "msg={}", msg);
    assert_eq!(env["provenance"]["commands"], json!([]));
}

#[test]
fn wasm_missing_module_unavailable() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc_path = write_wasm_descriptor(dir, "does-not-exist.wasm", "test-wasm");
    let desc = load_descriptor(&desc_path).unwrap();
    let policy_val = write_policy_with(&ws, &["git"], |_| {});
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_val);
    let policy = load_policy(&policy_path).unwrap();
    let env = perform_invoke(desc, policy, "git_status".into(), json!({}), 400);
    assert_eq!(env["error"]["code"], "UNAVAILABLE");
}

#[test]
fn wasm_fuel_exhaustion_limit_exceeded() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = wasm_env(&td, "infinite_loop.wasm", &["git"], |p| {
        p["limits"]["wasm_fuel"] = json!(1000);
    });
    let start = Instant::now();
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(env["error"]["code"], "LIMIT_EXCEEDED", "env={}", env);
}

#[test]
fn wasm_wall_timeout_epoch_interrupt() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = wasm_env(&td, "infinite_loop.wasm", &["git"], |p| {
        p["limits"]["wasm_fuel"] = json!(10_000_000_000u64);
        p["limits"]["invoke_timeout_ms"] = json!(200);
    });
    let start = Instant::now();
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(3), "elapsed {:?}", elapsed);
    assert_eq!(env["error"]["code"], "TIMEOUT", "env={}", env);
}

#[test]
fn wasm_host_exec_callback_receipt_and_handle_cleanup() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, args) = wasm_env(&td, "host_exec.wasm", &["git", "printf"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    assert_eq!(env["ok"], true, "env={}", env);
    assert_eq!(env["payload"]["status"], "hello");
    assert_valid_receipts(&env, 1);
    let rec = &env["provenance"]["commands"][0];
    assert_eq!(rec["argv"], json!(["printf", "hello"]));
    assert_eq!(rec["stdout"], "hello");
}

#[test]
fn wasm_host_exec_denied_event() {
    let td = tempfile::tempdir().unwrap();
    // Manifest requests git only, policy permits git but not printf -> callback denied.
    let (desc, policy, args) = wasm_env(&td, "host_exec.wasm", &["git"], |_| {});
    let env = perform_invoke(desc, policy, "git_status".into(), args, 400);
    // Fixture returns static ok payload after dropping error handle, but host exec denial
    // still recorded an event and no receipt.
    assert_eq!(env["provenance"]["commands"], json!([]));
    let events = env["provenance"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["permission"], "exec");
    assert_eq!(events[0]["target"], "printf");
}

#[test]
fn wasm_session_health_and_shutdown() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy, _) = wasm_env(&td, "basic.wasm", &["git"], |_| {});
    let mut session = AdapterSession::start(desc, policy, Some("git_status".into())).unwrap();
    let manifest = session.manifest_raw().unwrap();
    assert_eq!(manifest["adapter"]["id"], "test-wasm");
    session.initialize().unwrap();
    let health = session.health().unwrap();
    assert_eq!(health, json!({"ok": true, "adapter_id": "test-wasm"}));
    let dur = session.shutdown();
    assert!(dur < Duration::from_millis(200));
}

#[test]
fn canonical_output_is_sorted_and_ascii() {
    let v = json!({"b": "caf\u{e9}", "a": 1});
    assert_eq!(
        canonical_json_string(&v),
        r#"{"a":1,"b":"caf\u00e9"}"#
    );
}
