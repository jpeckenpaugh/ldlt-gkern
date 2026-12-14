#![allow(dead_code)]

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

pub const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_gkh-adapter-host")
}

pub fn run_cli(args: &[&str]) -> Output {
    Command::new(bin()).args(args).output().expect("spawn CLI")
}

pub fn run_cli_env(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn CLI")
}

pub fn create_ws(root: &Path, name: &str) -> PathBuf {
    let p = root.join(name);
    fs::create_dir_all(&p).unwrap();
    fs::canonicalize(&p).unwrap()
}

pub fn policy_value(ws: &Path, exec: &[&str]) -> Value {
    json!({
        "protocol_version": "gkh-adapter/1.0",
        "workspace": ws.to_string_lossy(),
        "permissions": {
            "exec": exec,
            "fs_read": [],
            "fs_write": [],
            "network": []
        },
        "limits": {
            "init_timeout_ms": 2000,
            "invoke_timeout_ms": 10000,
            "exec_timeout_ms": 5000,
            "max_output_bytes": 1048576,
            "wasm_fuel": 50000000,
            "wasm_memory_bytes": 16777216
        },
        "allowed_verbs": ["git_status"]
    })
}

pub fn write_policy(path: &Path, policy: &Value) {
    fs::write(path, serde_json::to_vec(policy).unwrap()).unwrap();
}

pub fn write_policy_with(ws: &Path, exec: &[&str], patch: impl FnOnce(&mut Value)) -> Value {
    let mut p = policy_value(ws, exec);
    patch(&mut p);
    p
}

pub fn dummy_descriptor(ws: &Path) -> gkh_adapter_host::Descriptor {
    gkh_adapter_host::Descriptor {
        id: "test-sidecar".into(),
        kind: "sidecar".into(),
        module: None,
        command: Some(vec!["python3".into()]),
        source_paths: vec![],
        dir: ws.to_path_buf(),
    }
}

pub fn make_context(
    dir: &Path,
    ws: &Path,
    exec: &[&str],
    patch: impl FnOnce(&mut Value),
) -> gkh_adapter_host::HostContext {
    let policy_path = dir.join("policy.json");
    let val = write_policy_with(ws, exec, patch);
    write_policy(&policy_path, &val);
    let policy = gkh_adapter_host::load_policy(&policy_path).expect("valid policy");
    let desc = dummy_descriptor(ws);
    gkh_adapter_host::HostContext::new(policy, desc, Some("git_status".into()))
}

pub fn copy_sidecar_script(dir: &Path, name: &str) -> PathBuf {
    let dst = dir.join(name);
    let src = Path::new(FIXTURES).join("sidecars").join(name);
    fs::copy(src, &dst).unwrap();
    dst
}

pub fn write_sidecar_descriptor(
    dir: &Path,
    script: &str,
    extra_args: &[&str],
) -> PathBuf {
    copy_sidecar_script(dir, "_common.py");
    copy_sidecar_script(dir, script);
    let mut command: Vec<String> = vec!["python3".into(), script.into()];
    for a in extra_args {
        command.push(a.to_string());
    }
    let desc = json!({
        "id": "test-sidecar",
        "kind": "sidecar",
        "command": command,
        "source_paths": [script]
    });
    let path = dir.join("descriptor.json");
    fs::write(&path, serde_json::to_vec(&desc).unwrap()).unwrap();
    path
}

pub fn write_wasm_descriptor(dir: &Path, wasm_filename: &str, id: &str) -> PathBuf {
    let wasm = Path::new(FIXTURES).join(wasm_filename);
    let desc = json!({
        "id": id,
        "kind": "wasm",
        "module": wasm.to_string_lossy(),
        "source_paths": ["guest.wasm"]
    });
    let path = dir.join(format!("{}-descriptor.json", id));
    fs::write(&path, serde_json::to_vec(&desc).unwrap()).unwrap();
    path
}

pub fn temp_ws() -> (TempDir, PathBuf) {
    let td = tempfile::tempdir().unwrap();
    let ws = create_ws(td.path(), "ws");
    (td, ws)
}

pub fn parse_stdout_json(output: &Output) -> Value {
    let s = String::from_utf8_lossy(&output.stdout);
    assert!(
        s.ends_with('\n') && !s.trim_end().contains('\n'),
        "stdout must be one JSON line, got: {:?}",
        s
    );
    serde_json::from_str(s.trim_end()).expect("stdout valid JSON")
}
