//! Adversarial fault-injection tests for the Phase 1 sidecar lifecycle.
//!
//! Exercises `SidecarClient` against hostile fixture sidecars:
//! - stderr flooding (> STDERR_CAPTURE_CAP and > OS pipe buffer)
//! - partial/truncated JSON line followed by EOF
//! - early stdout close while child + grandchild remain running
//! - external SIGKILL of sidecar child mid-request while grandchild is alive
//! - hang/timeout with SIGTERM-ignoring child + grandchild
//! - oversized stdout line (> MAX_LINE_BYTES)
//!
//! Verifies well-formed `HostError` + `error_envelope` shapes and asserts via
//! `ps` teardown checks that `kill_group` reaps the entire process group with
//! zero orphan processes left behind.

use gkh_adapter_host::error::{
    error_envelope, is_valid_error_code, HostError, ERROR_PROTOCOL_ERROR, ERROR_TIMEOUT,
};
use gkh_adapter_host::exec::HostContext;
use gkh_adapter_host::policy::{Descriptor, Limits, Permissions, Policy};
use gkh_adapter_host::sidecar::SidecarClient;
use gkh_adapter_host::PROTOCOL_VERSION;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn fixture_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("sidecars")
        .join("fault_sidecar.py")
}

fn make_descriptor_and_ctx(
    workdir: &Path,
    mode: &str,
    pid_file: Option<&Path>,
) -> (Descriptor, HostContext) {
    let mut cmd = vec![
        "python3".to_string(),
        fixture_script().to_string_lossy().into_owned(),
        mode.to_string(),
    ];
    if let Some(p) = pid_file {
        cmd.push(p.to_string_lossy().into_owned());
    }
    let descriptor = Descriptor {
        id: format!("fault.{}", mode.replace('_', "-")),
        kind: "sidecar".to_string(),
        module: None,
        command: Some(cmd),
        source_paths: Vec::new(),
        dir: workdir.to_path_buf(),
    };
    let policy = Policy {
        workspace: workdir.to_path_buf(),
        workspace_str: workdir.to_string_lossy().into_owned(),
        permissions: Permissions::default(),
        limits: Limits {
            init_timeout_ms: 2_000,
            invoke_timeout_ms: 2_000,
            exec_timeout_ms: 2_000,
            max_output_bytes: 65_536,
            wasm_fuel: 1_000_000,
            wasm_memory_bytes: 16 * 1024 * 1024,
        },
        allowed_verbs: vec!["git_status".to_string()],
        task_hints: None,
    };
    let ctx = HostContext::new(policy, descriptor.clone(), Some("git_status".to_string()));
    (descriptor, ctx)
}

/// Check whether a process or process group is still alive via POSIX `kill(target, 0)`.
fn pid_target_alive(target: i32) -> bool {
    let rc = unsafe { libc::kill(target, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Query `ps` for any live processes in process group `pgid` (or matching `extra_pid`).
/// Falls back to POSIX `kill(-pgid, 0)` / `kill(extra_pid, 0)` when `ps` is unavailable
/// or restricted (e.g. setuid `/bin/ps` under a macOS sandbox).
fn surviving_pids_in_group(pgid: u32, extra_pid: Option<u32>) -> Vec<u32> {
    if let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,pgid=,stat="])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut alive = Vec::new();
            for line in text.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() < 3 {
                    continue;
                }
                let Ok(pid) = parts[0].parse::<u32>() else {
                    continue;
                };
                let Ok(proc_pgid) = parts[1].parse::<u32>() else {
                    continue;
                };
                let stat = parts[2];
                // Ignore already-exited zombies waiting on init reap.
                if stat.starts_with('Z') {
                    continue;
                }
                if proc_pgid == pgid || extra_pid == Some(pid) {
                    alive.push(pid);
                }
            }
            return alive;
        }
    }

    let mut alive = Vec::new();
    if pid_target_alive(-(pgid as i32)) {
        alive.push(pgid);
    }
    if let Some(pid) = extra_pid {
        if pid != pgid && pid_target_alive(pid as i32) {
            alive.push(pid);
        }
    }
    alive
}

/// Poll `ps` up to `timeout` until no process in `pgid` (nor `extra_pid`) remains.
fn assert_no_orphans(pgid: u32, extra_pid: Option<u32>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let survivors = surviving_pids_in_group(pgid, extra_pid);
        if survivors.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "orphan process(es) survived teardown for pgid={pgid} extra_pid={extra_pid:?}: {survivors:?}"
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn read_pid_file_with_wait(path: &Path, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                return pid;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for grandchild pid file {}",
                path.display()
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_well_formed_error_envelope(
    adapter_id: &str,
    err: &HostError,
    expected_code: &str,
    workspace: &Path,
) {
    assert_eq!(
        err.code, expected_code,
        "unexpected HostError code: {err:?}"
    );
    assert!(is_valid_error_code(&err.code));
    assert!(!err.message.is_empty());

    let env = error_envelope(
        adapter_id,
        Some("git_status"),
        err,
        4000,
        &[],
        &[],
        &workspace.to_string_lossy(),
        &json!({"kind": "sidecar"}),
    );
    assert_eq!(env.get("protocol_version"), Some(&json!(PROTOCOL_VERSION)));
    assert_eq!(env.get("adapter_id"), Some(&json!(adapter_id)));
    assert_eq!(env.get("ok"), Some(&Value::Bool(false)));
    let err_obj = env
        .get("error")
        .and_then(Value::as_object)
        .expect("envelope must contain error object");
    assert_eq!(err_obj.get("code"), Some(&json!(expected_code)));
    assert!(
        err_obj
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty()),
        "error_envelope.error.message must be non-empty"
    );
}

#[test]
fn fault_stderr_flood_does_not_deadlock_and_caps_capture() {
    let tmp = TempDir::new().unwrap();
    let (desc, mut ctx) = make_descriptor_and_ctx(tmp.path(), "stderr_flood", None);
    let mut client = SidecarClient::spawn(&desc).expect("spawn stderr_flood");
    let pgid = client.pid();

    let result = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            5_000,
            &mut ctx,
        )
        .expect("stderr flood must not deadlock valid JSON-RPC response");
    assert_eq!(result, json!({"ok": true, "flooded": true}));

    // Give stderr reader thread a brief moment to drain, then verify capture cap (64 KiB).
    let _ = client.shutdown(&mut ctx);
    let captured = client.stderr_snippet();
    assert!(!captured.is_empty(), "expected non-empty stderr capture");
    assert!(
        captured.len() <= 65_536,
        "stderr capture exceeded 64 KiB cap: {} bytes",
        captured.len()
    );
    assert_no_orphans(pgid, None, Duration::from_millis(500));
}

#[test]
fn fault_partial_json_line_triggers_protocol_error_and_reaps_group() {
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("gc.pid");
    let (desc, mut ctx) = make_descriptor_and_ctx(tmp.path(), "partial_json_eof", Some(&pid_file));
    let mut client = SidecarClient::spawn(&desc).expect("spawn partial_json_eof");
    let pgid = client.pid();

    let err = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            5_000,
            &mut ctx,
        )
        .expect_err("truncated JSON line must fail with PROTOCOL_ERROR");
    assert_well_formed_error_envelope(&desc.id, &err, ERROR_PROTOCOL_ERROR, tmp.path());
    assert!(!client.is_alive(), "client should be dead after kill_group");

    let gc_pid = fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    assert_no_orphans(pgid, gc_pid, Duration::from_millis(500));
}

#[test]
fn fault_early_stdout_close_triggers_protocol_error_and_kills_live_group() {
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("gc.pid");
    let (desc, mut ctx) =
        make_descriptor_and_ctx(tmp.path(), "early_stdout_close", Some(&pid_file));
    let mut client = SidecarClient::spawn(&desc).expect("spawn early_stdout_close");
    let pgid = client.pid();

    let err = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            5_000,
            &mut ctx,
        )
        .expect_err("early stdout close must fail with PROTOCOL_ERROR");
    assert_well_formed_error_envelope(&desc.id, &err, ERROR_PROTOCOL_ERROR, tmp.path());
    assert!(!client.is_alive());

    let gc_pid = fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    assert_no_orphans(pgid, gc_pid, Duration::from_millis(500));
}

#[test]
fn fault_sigkill_mid_request_returns_protocol_error_and_reaps_grandchild() {
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("gc.pid");
    let (desc, mut ctx) = make_descriptor_and_ctx(tmp.path(), "wait_for_sigkill", Some(&pid_file));
    let mut client = SidecarClient::spawn(&desc).expect("spawn wait_for_sigkill");
    let pgid = client.pid();

    let pid_file_bg = pid_file.clone();
    let killer = thread::spawn(move || {
        let gc_pid = read_pid_file_with_wait(&pid_file_bg, Duration::from_secs(3));
        // Kill only the direct child PID (not the group), leaving the grandchild alive
        // so the host's kill_group() is responsible for reaping the grandchild.
        unsafe {
            libc::kill(pgid as i32, libc::SIGKILL);
        }
        gc_pid
    });

    let err = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            5_000,
            &mut ctx,
        )
        .expect_err("SIGKILL of sidecar mid-request must return PROTOCOL_ERROR");
    let gc_pid = killer.join().expect("killer thread panicked");

    assert_well_formed_error_envelope(&desc.id, &err, ERROR_PROTOCOL_ERROR, tmp.path());
    assert!(!client.is_alive());
    assert_no_orphans(pgid, Some(gc_pid), Duration::from_millis(500));
}

#[test]
fn fault_hang_ignoring_sigterm_times_out_and_sigkills_group() {
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("gc.pid");
    let (desc, mut ctx) =
        make_descriptor_and_ctx(tmp.path(), "hang_ignore_sigterm", Some(&pid_file));
    let mut client = SidecarClient::spawn(&desc).expect("spawn hang_ignore_sigterm");
    let pgid = client.pid();

    let err = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            300,
            &mut ctx,
        )
        .expect_err("hanging sidecar must time out");
    assert_well_formed_error_envelope(&desc.id, &err, ERROR_TIMEOUT, tmp.path());
    assert!(!client.is_alive());

    let gc_pid = fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    assert_no_orphans(pgid, gc_pid, Duration::from_millis(500));
}

#[test]
fn fault_oversized_line_returns_protocol_error_and_kills_group() {
    let tmp = TempDir::new().unwrap();
    let (desc, mut ctx) = make_descriptor_and_ctx(tmp.path(), "oversized_line", None);
    let mut client = SidecarClient::spawn(&desc).expect("spawn oversized_line");
    let pgid = client.pid();

    let err = client
        .request(
            "invoke",
            json!({"verb": "git_status", "args": {}}),
            5_000,
            &mut ctx,
        )
        .expect_err("line exceeding MAX_LINE_BYTES must fail with PROTOCOL_ERROR");
    assert_well_formed_error_envelope(&desc.id, &err, ERROR_PROTOCOL_ERROR, tmp.path());
    assert!(!client.is_alive());
    assert_no_orphans(pgid, None, Duration::from_millis(500));
}
