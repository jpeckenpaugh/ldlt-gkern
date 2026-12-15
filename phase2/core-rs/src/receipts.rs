//! Command receipts, canonical sealing, subprocess execution, and tool JSON.
//!
//! Direct port of `grounded_kernel/receipts.py`.

use crate::error::{KernelError, Result};
use crate::json::{canonical, now_utc_isoformat, python_repr, sha256_hex};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Serialize process creation. On macOS, concurrent `fork()` calls from a
/// multithreaded process can race libsystem_notify's atfork child handler
/// (`BUG IN CLIENT OF LIBPLATFORM: os_once_t is corrupt`), which kills the
/// child before exec. Holding this lock across `spawn()` keeps fork/atfork
/// handlers single-threaded for the whole process.
pub(crate) fn spawn_lock() -> MutexGuard<'static, ()> {
    SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Spawn a `Command` while holding the process-creation lock.
pub fn spawn_command(command: &mut Command) -> std::io::Result<Child> {
    let _guard = spawn_lock();
    command.spawn()
}

use std::os::unix::process::{CommandExt, ExitStatusExt};

/// Immutable record of one executed external command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReceipt {
    pub argv: Vec<String>,
    pub cwd: String,
    pub returncode: i64,
    pub stdout: String,
    pub stderr: String,
    pub started_at: String,
    pub duration_ms: i64,
    pub timed_out: bool,
    pub stdin: String,
    pub sha256: String,
    pub prev_sha256: String,
}

impl CommandReceipt {
    /// Construct an unsealed receipt (`sha256 = ""`, `prev_sha256 = ""`) with
    /// Python dataclass defaults for optional fields (`timed_out = false`,
    /// `stdin = ""`).
    pub fn new(
        argv: Vec<String>,
        cwd: String,
        returncode: i64,
        stdout: String,
        stderr: String,
        started_at: String,
        duration_ms: i64,
    ) -> Self {
        Self {
            argv,
            cwd,
            returncode,
            stdout,
            stderr,
            started_at,
            duration_ms,
            timed_out: false,
            stdin: String::new(),
            sha256: String::new(),
            prev_sha256: String::new(),
        }
    }

    /// Ordered dict matching Python `to_dict()` (11 keys, exact order).
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "argv".to_string(),
            Value::Array(self.argv.iter().cloned().map(Value::String).collect()),
        );
        map.insert("cwd".to_string(), Value::String(self.cwd.clone()));
        map.insert("returncode".to_string(), Value::from(self.returncode));
        map.insert("stdout".to_string(), Value::String(self.stdout.clone()));
        map.insert("stderr".to_string(), Value::String(self.stderr.clone()));
        map.insert(
            "started_at".to_string(),
            Value::String(self.started_at.clone()),
        );
        map.insert("duration_ms".to_string(), Value::from(self.duration_ms));
        map.insert("timed_out".to_string(), Value::Bool(self.timed_out));
        map.insert("stdin".to_string(), Value::String(self.stdin.clone()));
        map.insert("sha256".to_string(), Value::String(self.sha256.clone()));
        map.insert(
            "prev_sha256".to_string(),
            Value::String(self.prev_sha256.clone()),
        );
        map
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_dict())
    }

    /// Build the 11-field seal body with `sha256=""` and `prev_sha256=prev`.
    fn seal_body(&self, prev_sha256: &str) -> Value {
        let mut map = Map::new();
        map.insert(
            "argv".to_string(),
            Value::Array(self.argv.iter().cloned().map(Value::String).collect()),
        );
        map.insert("cwd".to_string(), Value::String(self.cwd.clone()));
        map.insert("returncode".to_string(), Value::from(self.returncode));
        map.insert("stdout".to_string(), Value::String(self.stdout.clone()));
        map.insert("stderr".to_string(), Value::String(self.stderr.clone()));
        map.insert(
            "started_at".to_string(),
            Value::String(self.started_at.clone()),
        );
        map.insert("duration_ms".to_string(), Value::from(self.duration_ms));
        map.insert("timed_out".to_string(), Value::Bool(self.timed_out));
        map.insert("stdin".to_string(), Value::String(self.stdin.clone()));
        map.insert("sha256".to_string(), Value::String(String::new()));
        map.insert(
            "prev_sha256".to_string(),
            Value::String(prev_sha256.to_string()),
        );
        Value::Object(map)
    }

    /// Recompute the seal over this receipt's body with an explicit prev hash.
    pub fn recompute_hash(&self, prev_sha256: &str) -> String {
        let body = self.seal_body(prev_sha256);
        sha256_hex(canonical(&body).as_bytes())
    }

    /// Deterministically seal this receipt, chaining to `prev_sha256`.
    pub fn seal(&self, prev_sha256: &str) -> Self {
        let hash = self.recompute_hash(prev_sha256);
        let mut sealed = self.clone();
        sealed.sha256 = hash;
        sealed.prev_sha256 = prev_sha256.to_string();
        sealed
    }

    /// Recompute the seal using this receipt's own `prev_sha256` and compare.
    /// Returns false for an unsealed receipt (empty `sha256`).
    pub fn is_seal_valid(&self) -> bool {
        if self.sha256.is_empty() {
            return false;
        }
        self.recompute_hash(&self.prev_sha256) == self.sha256
    }

    /// Convert a scenario `receiptInput` object into a `CommandReceipt`,
    /// preserving supplied fields and filling optional defaults.
    pub fn from_value(value: &Value) -> Result<Self> {
        let obj = value
            .as_object()
            .ok_or_else(|| KernelError::type_error("CommandReceipt must be a JSON object"))?;
        let argv = match obj.get("argv") {
            Some(Value::Array(items)) => {
                let mut argv = Vec::with_capacity(items.len());
                for item in items {
                    let s = item.as_str().ok_or_else(|| {
                        KernelError::type_error("CommandReceipt.argv must be a list of strings")
                    })?;
                    argv.push(s.to_string());
                }
                argv
            }
            _ => {
                return Err(KernelError::type_error(
                    "CommandReceipt.argv must be a list of strings",
                ))
            }
        };
        let req_str = |key: &str| -> Result<String> {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    KernelError::type_error(format!("CommandReceipt.{key} must be a string"))
                })
        };
        let req_int = |key: &str| -> Result<i64> {
            obj.get(key).and_then(Value::as_i64).ok_or_else(|| {
                KernelError::type_error(format!("CommandReceipt.{key} must be an integer"))
            })
        };
        let opt_bool = |key: &str, default: bool| -> Result<bool> {
            match obj.get(key) {
                None => Ok(default),
                Some(Value::Bool(b)) => Ok(*b),
                Some(_) => Err(KernelError::type_error(format!(
                    "CommandReceipt.{key} must be a boolean"
                ))),
            }
        };
        let opt_str = |key: &str| -> Result<String> {
            match obj.get(key) {
                None => Ok(String::new()),
                Some(Value::String(s)) => Ok(s.clone()),
                Some(_) => Err(KernelError::type_error(format!(
                    "CommandReceipt.{key} must be a string"
                ))),
            }
        };
        Ok(Self {
            argv,
            cwd: req_str("cwd")?,
            returncode: req_int("returncode")?,
            stdout: req_str("stdout")?,
            stderr: req_str("stderr")?,
            started_at: req_str("started_at")?,
            duration_ms: req_int("duration_ms")?,
            timed_out: opt_bool("timed_out", false)?,
            stdin: opt_str("stdin")?,
            sha256: opt_str("sha256")?,
            prev_sha256: opt_str("prev_sha256")?,
        })
    }
}

/// True when a JSON value is an object containing all required receipt keys
/// (`argv,cwd,returncode,stdout,stderr,started_at,duration_ms`).
pub fn is_receipt_object(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    [
        "argv",
        "cwd",
        "returncode",
        "stdout",
        "stderr",
        "started_at",
        "duration_ms",
    ]
    .iter()
    .all(|key| obj.contains_key(*key))
}

/// Run `argv` directly (never through a shell) with a hard timeout.
///
/// Mirrors Python `run_command`: new process group, piped stdout/stderr,
/// stdin piped iff `input_text` is Some, environment replaced iff `env` is
/// Some. Missing executable raises `KernelError`; other OS errors return an
/// unsealed receipt; timeout kills the process group and appends the exact
/// TIMEOUT marker to stderr.
pub fn run_command(
    argv: &[String],
    cwd: &str,
    timeout: i64,
    env: Option<&HashMap<String, String>>,
    input_text: Option<&str>,
) -> Result<CommandReceipt> {
    let started_at = now_utc_isoformat();
    let t0 = Instant::now();

    let program = argv.first().map(String::as_str).unwrap_or("");
    let mut command = Command::new(program);
    command
        .args(argv.iter().skip(1))
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input_text.is_some() {
        command.stdin(Stdio::piped());
    }
    if let Some(env_map) = env {
        command.env_clear();
        for (key, value) in env_map {
            command.env(key, value);
        }
    }
    // New process group led by the child pid so timeout can kill the whole tree.
    command.process_group(0);

    let mut child = match spawn_command(&mut command) {
        Ok(child) => child,
        Err(err) => {
            let cmd_name = argv.first().map(String::as_str).unwrap_or("");
            if err.raw_os_error() == Some(libc::ENOENT) {
                let cwd_missing = !Path::new(cwd).is_dir();
                let filename = if cwd_missing { cwd } else { cmd_name };
                let exc = format!("[Errno 2] No such file or directory: '{filename}'");
                let mut hint = "";
                if !cmd_name.is_empty()
                    && cmd_name
                        .chars()
                        .any(|ch| matches!(ch, '|' | '>' | ';' | '&' | '\'' | '"' | '(' | ')'))
                {
                    hint = " The command contains shell syntax (pipes/redirects/quotes) \u{2014} k.exec does NOT run a shell. Either pass an argv array (['find', path, '-name', pattern]) or wrap in ['sh', '-c', 'your shell line'].";
                }
                return Err(KernelError::Kernel(format!(
                    "required CLI not found on PATH: {} ({}). The kernel orchestrates real local CLIs; install it or fix PATH.{}",
                    python_repr(cmd_name),
                    exc,
                    hint
                )));
            }
            let filename = if cmd_name.is_empty() {
                program
            } else {
                cmd_name
            };
            let exc = python_os_error(&err, filename);
            return Ok(CommandReceipt {
                argv: argv.to_vec(),
                cwd: cwd.to_string(),
                returncode: -1,
                stdout: String::new(),
                stderr: format!("[grounded-kernel] OS ERROR: {exc}"),
                started_at,
                duration_ms: t0.elapsed().as_millis() as i64,
                timed_out: false,
                stdin: input_text.unwrap_or("").to_string(),
                sha256: String::new(),
                prev_sha256: String::new(),
            });
        }
    };

    let pid = child.id() as i32;
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();

    let _stdout_thread = stdout_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = out_tx.send(buf);
        })
    });
    let _stderr_thread = stderr_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = err_tx.send(buf);
        })
    });
    if let Some(mut stdin_pipe) = stdin_pipe {
        let payload = input_text.unwrap_or("").as_bytes().to_vec();
        let _stdin_thread = thread::spawn(move || {
            let _ = stdin_pipe.write_all(&payload);
            drop(stdin_pipe);
        });
    }

    let timeout_dur = if timeout > 0 {
        Duration::from_secs(timeout as u64)
    } else {
        Duration::from_secs(0)
    };
    let deadline = Instant::now() + timeout_dur;

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break None;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(err) => {
                return Err(KernelError::Kernel(format!(
                    "wait failed for process {pid}: {err}"
                )));
            }
        }
    };

    if let Some(status) = status {
        let stdout_bytes = out_rx.recv().unwrap_or_default();
        let stderr_bytes = err_rx.recv().unwrap_or_default();
        let returncode = if let Some(code) = status.code() {
            code as i64
        } else {
            -(status.signal().unwrap_or(0) as i64)
        };
        let receipt = CommandReceipt {
            argv: argv.to_vec(),
            cwd: cwd.to_string(),
            returncode,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            started_at,
            duration_ms: t0.elapsed().as_millis() as i64,
            timed_out: false,
            stdin: input_text.unwrap_or("").to_string(),
            sha256: String::new(),
            prev_sha256: String::new(),
        };
        return Ok(receipt.seal(""));
    }

    // Timeout: SIGKILL the whole process group.
    if pid > 0 {
        // SAFETY: `pid` is the process-group leader of the child we spawned
        // with `process_group(0)`; `-pid` delivers SIGKILL to that process
        // group only and touches no Rust memory.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let collect_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= collect_deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => break,
        }
    }
    let stdout_bytes = recv_until(&out_rx, collect_deadline);
    let stderr_bytes = recv_until(&err_rx, collect_deadline);
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned()
        + &format!("\n[grounded-kernel] TIMEOUT after {timeout}s; output above is partial.");
    let receipt = CommandReceipt {
        argv: argv.to_vec(),
        cwd: cwd.to_string(),
        returncode: -1,
        stdout,
        stderr,
        started_at,
        duration_ms: t0.elapsed().as_millis() as i64,
        timed_out: true,
        stdin: input_text.unwrap_or("").to_string(),
        sha256: String::new(),
        prev_sha256: String::new(),
    };
    Ok(receipt.seal(""))
}

fn recv_until(rx: &mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Vec<u8> {
    loop {
        match rx.try_recv() {
            Ok(buf) => return buf,
            Err(TryRecvError::Disconnected) => return Vec::new(),
            Err(TryRecvError::Empty) => {
                if Instant::now() >= deadline {
                    return Vec::new();
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

fn python_os_error(err: &std::io::Error, filename: &str) -> String {
    if let Some(code) = err.raw_os_error() {
        let full = std::io::Error::from_raw_os_error(code).to_string();
        let suffix = format!(" (os error {code})");
        let message = full.strip_suffix(&suffix).unwrap_or(&full);
        format!("[Errno {code}] {message}: '{filename}'")
    } else {
        err.to_string()
    }
}

/// Parse the first JSON value found in `stdout`, scanning left-to-right for
/// `{` or `[` and tolerating banner/trailing non-JSON text.
pub fn parse_tool_json(stdout: &str) -> Option<Value> {
    for (idx, ch) in stdout.char_indices() {
        if ch == '{' || ch == '[' {
            let candidate = &stdout[idx..];
            let mut stream = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
            if let Some(Ok(value)) = stream.next() {
                return Some(value);
            }
        }
    }
    None
}
