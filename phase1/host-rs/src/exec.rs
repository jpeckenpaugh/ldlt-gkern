//! Host brokered process execution and path/policy enforcement.

use crate::error::{
    HostError, ERROR_CAPABILITY_DENIED, ERROR_INVALID_ARGS, ERROR_PATH_NOT_FOUND,
    ERROR_PATH_OUTSIDE_WORKSPACE, ERROR_TIMEOUT, ERROR_UNAVAILABLE,
};
use crate::policy::{permission_event, Descriptor, Policy};
use crate::receipt::{now_rfc3339_micros, CommandReceipt};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct HostContext {
    pub policy: Policy,
    pub descriptor: Descriptor,
    pub verb: Option<String>,
    pub receipts: Vec<Value>,
    pub events: Vec<Value>,
    pub prev_sha256: String,
}

impl HostContext {
    pub fn new(policy: Policy, descriptor: Descriptor, verb: Option<String>) -> Self {
        HostContext {
            policy,
            descriptor,
            verb,
            receipts: Vec::new(),
            events: Vec::new(),
            prev_sha256: String::new(),
        }
    }

    pub fn reset_for_invoke(&mut self, verb: &str) {
        self.verb = Some(verb.to_string());
        self.receipts.clear();
        self.events.clear();
        self.prev_sha256.clear();
    }

    pub fn verb_str(&self) -> &str {
        self.verb.as_deref().unwrap_or("")
    }

    pub fn push_event(&mut self, permission: &str, target: &str, message: &str) {
        let v = permission_event(permission, target, self.verb_str(), message);
        self.events.push(v);
    }

    pub fn append_receipt(&mut self, mut receipt: CommandReceipt) -> Value {
        receipt.prev_sha256 = self.prev_sha256.clone();
        let sha = receipt.seal();
        self.prev_sha256 = sha;
        let v = receipt.to_value();
        self.receipts.push(v.clone());
        v
    }

    pub fn inside_workspace(&self, path: &Path) -> bool {
        path.starts_with(&self.policy.workspace)
    }

    /// Resolve `git_status(path=...)` per PROTOCOL.md §1.1. Returns canonical
    /// absolute path string.
    pub fn resolve_path_arg(&mut self, raw: &str) -> Result<String, HostError> {
        if raw.is_empty() {
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                "path must be a non-empty string",
            ));
        }
        if raw.contains('\0') {
            return Err(HostError::new(ERROR_INVALID_ARGS, "path must not contain NUL"));
        }
        let p = Path::new(raw);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.policy.workspace.join(p)
        };
        let canon = match fs::canonicalize(&candidate) {
            Ok(c) => c,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    return Err(HostError::new(
                        ERROR_PATH_NOT_FOUND,
                        format!("path '{}' does not exist", raw),
                    ));
                }
                return Err(HostError::new(
                    ERROR_INVALID_ARGS,
                    format!("path '{}' cannot be canonicalized: {}", raw, e),
                ));
            }
        };
        if !self.inside_workspace(&canon) {
            self.push_event("fs_read", raw, "path outside workspace");
            return Err(HostError::new(
                ERROR_PATH_OUTSIDE_WORKSPACE,
                format!("path '{}' is outside the workspace", raw),
            )
            .with_target(raw.to_string()));
        }
        let meta = fs::metadata(&canon).map_err(|e| {
            HostError::new(
                ERROR_INVALID_ARGS,
                format!("path '{}' metadata error: {}", raw, e),
            )
        })?;
        if !meta.is_dir() {
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                format!("path '{}' is not a directory", raw),
            ));
        }
        canon.to_str().map(|s| s.to_string()).ok_or_else(|| {
            HostError::new(
                ERROR_INVALID_ARGS,
                format!("path '{}' is not valid UTF-8", raw),
            )
        })
    }
}

/// Distinguish ordinary host/exec denials from an in-flight invocation
/// deadline firing while the command was running.
#[derive(Debug)]
pub enum ExecError {
    Denied(HostError),
    InvokeTimeout(HostError),
}

impl ExecError {
    pub fn into_error(self) -> HostError {
        match self {
            ExecError::Denied(e) => e,
            ExecError::InvokeTimeout(e) => e,
        }
    }
}

#[derive(Debug)]
pub struct ExecParams {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub stdin: Option<String>,
}

/// Validate host/exec params shape (§4.1 step 1). Malformed requests are
/// protocol/arg errors and never record events.
pub fn parse_exec_params(params: &Value) -> Result<ExecParams, HostError> {
    let obj = params.as_object().ok_or_else(|| {
        HostError::new(ERROR_INVALID_ARGS, "host/exec params must be an object")
    })?;
    for k in obj.keys() {
        if k != "argv" && k != "cwd" && k != "stdin" {
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                format!("host/exec params: unknown key '{}'", k),
            ));
        }
    }
    let argv_val = obj.get("argv").ok_or_else(|| {
        HostError::new(ERROR_INVALID_ARGS, "host/exec params: missing 'argv'")
    })?;
    let arr = argv_val.as_array().ok_or_else(|| {
        HostError::new(ERROR_INVALID_ARGS, "host/exec params: 'argv' must be an array")
    })?;
    if arr.is_empty() {
        return Err(HostError::new(
            ERROR_INVALID_ARGS,
            "host/exec params: 'argv' must be non-empty",
        ));
    }
    let mut argv = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            HostError::new(
                ERROR_INVALID_ARGS,
                "host/exec params: argv entries must be strings",
            )
        })?;
        if s.is_empty() {
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                "host/exec params: argv entries must be non-empty",
            ));
        }
        if s.contains('\0') {
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                "host/exec params: argv entries must not contain NUL",
            ));
        }
        argv.push(s.to_string());
    }
    let cwd = match obj.get("cwd") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                HostError::new(ERROR_INVALID_ARGS, "host/exec params: 'cwd' must be a string")
            })?;
            if s.contains('\0') {
                return Err(HostError::new(
                    ERROR_INVALID_ARGS,
                    "host/exec params: 'cwd' must not contain NUL",
                ));
            }
            Some(s.to_string())
        }
    };
    let stdin = match obj.get("stdin") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                HostError::new(
                    ERROR_INVALID_ARGS,
                    "host/exec params: 'stdin' must be a string",
                )
            })?;
            Some(s.to_string())
        }
    };
    Ok(ExecParams { argv, cwd, stdin })
}

/// Resolve and validate cwd per §4.1(3).
pub fn resolve_cwd(ctx: &mut HostContext, raw_cwd: Option<&str>) -> Result<PathBuf, HostError> {
    let raw = match raw_cwd {
        Some(s) => s.to_string(),
        None => ctx.policy.workspace_str.clone(),
    };
    let p = Path::new(&raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        ctx.policy.workspace.join(p)
    };
    let canon = match fs::canonicalize(&candidate) {
        Ok(c) => c,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                return Err(HostError::new(
                    ERROR_PATH_NOT_FOUND,
                    format!("cwd '{}' does not exist", raw),
                ));
            }
            return Err(HostError::new(
                ERROR_INVALID_ARGS,
                format!("cwd '{}' cannot be canonicalized: {}", raw, e),
            ));
        }
    };
    let meta = fs::metadata(&canon).map_err(|e| {
        HostError::new(
            ERROR_INVALID_ARGS,
            format!("cwd '{}' metadata error: {}", raw, e),
        )
    })?;
    if !meta.is_dir() {
        return Err(HostError::new(
            ERROR_INVALID_ARGS,
            format!("cwd '{}' is not a directory", raw),
        ));
    }
    if !ctx.inside_workspace(&canon) {
        ctx.push_event("exec", &raw, "cwd outside workspace");
        return Err(HostError::new(
            ERROR_PATH_OUTSIDE_WORKSPACE,
            format!("cwd '{}' is outside the workspace", raw),
        )
        .with_target(raw));
    }
    Ok(canon)
}

pub fn format_timeout_seconds(timeout_ms: u64) -> String {
    if timeout_ms % 1000 == 0 {
        format!("{}", timeout_ms / 1000)
    } else {
        let whole = timeout_ms / 1000;
        let frac = timeout_ms % 1000;
        let mut s = format!("{:03}", frac);
        while s.ends_with('0') {
            s.pop();
        }
        format!("{}.{}", whole, s)
    }
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    cap: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::with_capacity(cap.min(8192));
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if captured.len() < cap {
                        let take = (cap - captured.len()).min(n);
                        captured.extend_from_slice(&buf[..take]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        captured
    })
}

fn kill_process_group(pid: u32, child: &mut std::process::Child) {
    // Child is placed in its own process group with pgid == pid.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    let _ = child.kill();
}

/// Execute a validated host/exec request per PROTOCOL.md §4.1.
pub fn exec_broker(
    ctx: &mut HostContext,
    params: &Value,
    invoke_deadline: Option<Instant>,
    invoke_timeout_ms: Option<u64>,
) -> Result<Value, ExecError> {
    let parsed = parse_exec_params(params).map_err(ExecError::Denied)?;

    // Step 2: argv[0] exact allowlist.
    if !ctx.policy.permissions.exec.iter().any(|e| e == &parsed.argv[0]) {
        ctx.push_event(
            "exec",
            &parsed.argv[0],
            "executable not allowed by policy",
        );
        return Err(ExecError::Denied(
            HostError::new(
                ERROR_CAPABILITY_DENIED,
                "executable not allowed by policy",
            )
            .with_target(parsed.argv[0].clone()),
        ));
    }

    // Step 3: cwd resolution/containment.
    let cwd = resolve_cwd(ctx, parsed.cwd.as_deref()).map_err(ExecError::Denied)?;
    let cwd_str = cwd.to_string_lossy().into_owned();

    // Step 4: spawn directly (no shell), own process group, piped stdio.
    let started_at = now_rfc3339_micros();
    let start_instant = Instant::now();
    let mut cmd = Command::new(&parsed.argv[0]);
    cmd.args(&parsed.argv[1..])
        .current_dir(&cwd)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(if parsed.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Place child in its own process group (pgid = child pid).
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // Step 5: missing executable / spawn failure -> UNAVAILABLE, no receipt.
            return Err(ExecError::Denied(HostError::new(
                ERROR_UNAVAILABLE,
                format!("failed to spawn '{}': {}", parsed.argv[0], e),
            )));
        }
    };
    let pid = child.id();
    let cap = ctx.policy.limits.max_output_bytes as usize;
    let stdout_handle = child
        .stdout
        .take()
        .map(|r| spawn_pipe_reader(r, cap));
    let stderr_handle = child
        .stderr
        .take()
        .map(|r| spawn_pipe_reader(r, cap));
    let stdin_writer = if let (Some(data), Some(mut stdin_pipe)) =
        (parsed.stdin.clone(), child.stdin.take())
    {
        Some(thread::spawn(move || {
            let bytes = data.into_bytes();
            let _ = stdin_pipe.write_all(&bytes);
            let _ = stdin_pipe.flush();
        }))
    } else {
        None
    };

    let spawn_instant = Instant::now();
    let exec_timeout_ms = ctx.policy.limits.exec_timeout_ms;
    let exec_deadline = spawn_instant + Duration::from_millis(exec_timeout_ms);

    let mut timed_out = false;
    let mut invoke_timeout_fired = false;
    let returncode: i64;
    let wait_result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                returncode = status.code().map(|c| c as i64).unwrap_or(-1);
                break Ok(());
            }
            Ok(None) => {}
            Err(e) => {
                kill_process_group(pid, &mut child);
                let _ = child.wait();
                returncode = -1;
                break Err(e);
            }
        }
        let now = Instant::now();
        let effective_deadline = match invoke_deadline {
            Some(inv) if inv <= exec_deadline => inv,
            _ => exec_deadline,
        };
        if now >= effective_deadline {
            let is_invoke = match invoke_deadline {
                Some(inv) => inv <= exec_deadline && now >= inv,
                None => false,
            };
            kill_process_group(pid, &mut child);
            let _ = child.wait();
            timed_out = true;
            invoke_timeout_fired = is_invoke;
            returncode = -1;
            break Ok(());
        }
        let remaining = effective_deadline.saturating_duration_since(now);
        thread::sleep(remaining.min(Duration::from_millis(1)));
    };

    let stdout_bytes = stdout_handle
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    if let Some(h) = stdin_writer {
        let _ = h.join();
    }
    if let Err(e) = wait_result {
        let _ = e;
        return Err(ExecError::Denied(HostError::new(
            ERROR_UNAVAILABLE,
            format!("failed to wait for '{}'", parsed.argv[0]),
        )));
    }

    let duration_ms = start_instant.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let mut stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    if timed_out {
        let seconds = if invoke_timeout_fired {
            invoke_timeout_ms.unwrap_or(exec_timeout_ms)
        } else {
            exec_timeout_ms
        };
        stderr.push_str(&format!(
            "\n[grounded-kernel] TIMEOUT after {}s; output above is partial.",
            format_timeout_seconds(seconds)
        ));
    }
    let stdin_text = parsed.stdin.clone().unwrap_or_default();
    let receipt = CommandReceipt::new_unsealed(
        parsed.argv.clone(),
        cwd_str,
        returncode,
        stdout,
        stderr,
        started_at,
        duration_ms,
        timed_out,
        stdin_text,
        String::new(),
    );
    let receipt_value = ctx.append_receipt(receipt);

    if invoke_timeout_fired {
        let ms = invoke_timeout_ms.unwrap_or(exec_timeout_ms);
        return Err(ExecError::InvokeTimeout(HostError::new(
            ERROR_TIMEOUT,
            format!("invocation timed out after {} ms", ms),
        )));
    }
    Ok(receipt_value)
}
