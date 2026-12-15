//! Persistent Python plugin sidecar client and `host.exec` broker.
//!
//! Implements the Rust side of `phase2/BRIDGE_PROTOCOL.md`
//! (`gkh-plugin-bridge/1.0`): lazy sidecar spawn, NDJSON JSON-RPC 2.0 framing,
//! callback brokering with policy enforcement, receipt issuance, deadlines,
//! and process-group teardown. No async runtime; a reader thread plus channel
//! `recv_timeout` enforces wall-clock deadlines and drains stderr to avoid
//! pipe deadlock.

use crate::json::{canonical, python_str};
use crate::receipts::{run_command, spawn_command, CommandReceipt};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default allowlisted executables (`gitops`/`repomap` use `git`, `ci` uses `bash`).
pub const DEFAULT_ALLOWED_EXEC: [&str; 2] = ["git", "bash"];
/// Default kernel command timeout in seconds.
pub const DEFAULT_KERNEL_TIMEOUT_S: i64 = 60;
/// Maximum timeout allowed by bridge policy.
pub const DEFAULT_MAX_TIMEOUT_S: i64 = 900;
/// Maximum wire frame content size (16 MiB).
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Wall-clock deadline for one `manifest`/`invoke` request, including callbacks.
pub const DEFAULT_INVOKE_DEADLINE_S: u64 = 120;
const STDERR_TAIL_BYTES: usize = 16 * 1024;

/// Bridge policy from `BRIDGE_PROTOCOL.md` §4.1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgePolicy {
    pub allowed_exec: Vec<String>,
    pub workspace_containment: bool,
    pub allow_env_override: bool,
    pub kernel_timeout_s: i64,
    pub max_timeout_s: i64,
    pub max_frame_bytes: usize,
    pub invoke_deadline_s: u64,
}

impl Default for BridgePolicy {
    fn default() -> Self {
        Self {
            allowed_exec: DEFAULT_ALLOWED_EXEC
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            workspace_containment: true,
            allow_env_override: false,
            kernel_timeout_s: DEFAULT_KERNEL_TIMEOUT_S,
            max_timeout_s: DEFAULT_MAX_TIMEOUT_S,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            invoke_deadline_s: DEFAULT_INVOKE_DEADLINE_S,
        }
    }
}

/// Session context carried on every `manifest`/`invoke` request and used to
/// build core `Response` provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionContext {
    pub workspace: String,
    pub atheneum_db: String,
    pub git_head: Option<String>,
    pub session_id: String,
    pub project: String,
}

impl SessionContext {
    pub fn new(
        workspace: impl Into<String>,
        atheneum_db: impl Into<String>,
        git_head: Option<String>,
        session_id: impl Into<String>,
        project: impl Into<String>,
    ) -> Self {
        Self {
            workspace: workspace.into(),
            atheneum_db: atheneum_db.into(),
            git_head,
            session_id: session_id.into(),
            project: project.into(),
        }
    }

    /// Ordered session object sent on the wire.
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "workspace".to_string(),
            Value::String(self.workspace.clone()),
        );
        map.insert(
            "atheneum_db".to_string(),
            Value::String(self.atheneum_db.clone()),
        );
        map.insert(
            "git_head".to_string(),
            self.git_head
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert(
            "session_id".to_string(),
            Value::String(self.session_id.clone()),
        );
        map.insert("project".to_string(), Value::String(self.project.clone()));
        Value::Object(map)
    }

    /// Kernel `_dbs()` snapshot: only `atheneum` for the standalone session.
    pub fn dbs(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "atheneum".to_string(),
            Value::String(self.atheneum_db.clone()),
        );
        map
    }
}

/// Sidecar launch/environment/broker configuration.
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub python: PathBuf,
    pub plugin_host: PathBuf,
    pub pythonpath: PathBuf,
    pub workspace: PathBuf,
    pub environment: HashMap<String, String>,
    pub policy: BridgePolicy,
}

impl BridgeConfig {
    /// Build a config rooted at `repo_root` using the standard repo layout.
    pub fn with_repo_root(
        repo_root: impl AsRef<Path>,
        workspace: impl AsRef<Path>,
        environment: HashMap<String, String>,
    ) -> Self {
        let repo_root = repo_root.as_ref();
        let workspace = fs::canonicalize(workspace.as_ref())
            .unwrap_or_else(|_| workspace.as_ref().to_path_buf());
        Self {
            python: repo_root
                .join("grounded-kernel")
                .join(".venv")
                .join("bin")
                .join("python"),
            plugin_host: repo_root
                .join("phase2")
                .join("bridge")
                .join("plugin_host.py"),
            pythonpath: repo_root.join("grounded-kernel").join("src"),
            workspace,
            environment,
            policy: BridgePolicy::default(),
        }
    }

    /// Default config for this repository checkout (absolute paths).
    pub fn default_for(workspace: impl AsRef<Path>, environment: HashMap<String, String>) -> Self {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .unwrap_or(manifest_dir);
        Self::with_repo_root(repo_root, workspace, environment)
    }

    pub fn with_python(mut self, python: impl Into<PathBuf>) -> Self {
        self.python = python.into();
        self
    }

    pub fn with_plugin_host(mut self, plugin_host: impl Into<PathBuf>) -> Self {
        self.plugin_host = plugin_host.into();
        self
    }

    pub fn with_policy(mut self, policy: BridgePolicy) -> Self {
        self.policy = policy;
        self
    }
}

/// JSON-RPC error object returned by the sidecar.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

/// Bridge-level error: either a valid JSON-RPC error response from the
/// sidecar, or a transport/protocol failure (which kills the sidecar and
/// quarantines the request).
#[derive(Clone, Debug)]
pub enum BridgeError {
    Rpc(RpcError),
    Protocol(String),
}

impl BridgeError {
    /// Detail string for protocol failures (without the quarantine prefix).
    pub fn protocol_detail(&self) -> Option<&str> {
        match self {
            Self::Protocol(detail) => Some(detail),
            Self::Rpc(_) => None,
        }
    }
}

/// Result of an `invoke` call, including receipts issued by `host.exec`
/// callbacks during that invocation.
#[derive(Clone, Debug)]
pub struct InvokeOutcome {
    pub result: Value,
    pub issued: Vec<CommandReceipt>,
}

#[derive(Debug)]
enum ReaderEvent {
    Frame(Vec<u8>),
    Error(String),
}

#[derive(Debug)]
enum ExecOutcome {
    Receipt(CommandReceipt),
    Denied(BrokerDenial),
}

#[derive(Debug)]
struct BrokerDenial {
    code: i64,
    message: String,
    data: Value,
}

/// One lazy Python plugin-host process.
pub struct Bridge {
    config: BridgeConfig,
    child: Option<Child>,
    child_pid: Option<u32>,
    stdin: Option<ChildStdin>,
    rx: Option<Receiver<ReaderEvent>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
    stderr_thread: Option<JoinHandle<()>>,
    next_id: u64,
    spawned: bool,
    failed: Option<String>,
    closed: bool,
}

impl Bridge {
    pub fn new(mut config: BridgeConfig) -> Self {
        config.workspace =
            fs::canonicalize(&config.workspace).unwrap_or_else(|_| config.workspace.clone());
        Self {
            config,
            child: None,
            child_pid: None,
            stdin: None,
            rx: None,
            reader_thread: None,
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stderr_thread: None,
            next_id: 0,
            spawned: false,
            failed: None,
            closed: false,
        }
    }

    pub fn policy(&self) -> &BridgePolicy {
        &self.config.policy
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    pub fn is_spawned(&self) -> bool {
        self.spawned
    }

    pub fn sidecar_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Bounded tail of sidecar stderr diagnostics (best-effort).
    pub fn stderr_tail(&self) -> String {
        let guard = match self.stderr_tail.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let bytes: Vec<u8> = guard.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn build_sidecar_env(&self) -> HashMap<String, String> {
        let mut env = self.config.environment.clone();
        let src = self.config.pythonpath.to_string_lossy().into_owned();
        let pythonpath = match env.get("PYTHONPATH") {
            Some(existing) if !existing.is_empty() => format!("{src}:{existing}"),
            _ => src,
        };
        env.insert("PYTHONPATH".to_string(), pythonpath);
        env.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string());
        env.insert("PYTHONHASHSEED".to_string(), "0".to_string());
        env
    }

    fn spawn(&mut self) -> Result<(), BridgeError> {
        let env = self.build_sidecar_env();
        let mut command = Command::new(&self.config.python);
        command
            .arg("-u")
            .arg(&self.config.plugin_host)
            .current_dir(&self.config.workspace)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.process_group(0);

        let mut child = match spawn_command(&mut command) {
            Ok(child) => child,
            Err(err) => {
                let detail = format!("failed to spawn plugin host: {err}");
                self.failed = Some(detail.clone());
                return Err(BridgeError::Protocol(detail));
            }
        };
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        if stdin.is_none() || stdout.is_none() {
            let _ = child.kill();
            let _ = child.wait();
            let detail = "plugin host pipes unavailable".to_string();
            self.failed = Some(detail.clone());
            return Err(BridgeError::Protocol(detail));
        }

        let max_frame = self.config.policy.max_frame_bytes;
        let (tx, rx) = mpsc::channel();
        let reader_thread = thread::spawn(move || match stdout {
            Some(stdout) => read_frames(stdout, max_frame, tx),
            None => {
                let _ = tx.send(ReaderEvent::Error(
                    "plugin host stdout unavailable".to_string(),
                ));
            }
        });
        let tail = self.stderr_tail.clone();
        let stderr_thread = thread::spawn(move || {
            if let Some(stderr) = stderr {
                drain_stderr(stderr, tail);
            }
        });

        self.child = Some(child);
        self.child_pid = Some(pid);
        self.stdin = stdin;
        self.rx = Some(rx);
        self.reader_thread = Some(reader_thread);
        self.stderr_thread = Some(stderr_thread);
        self.spawned = true;
        Ok(())
    }

    fn ensure_started(&mut self) -> Result<(), BridgeError> {
        if let Some(detail) = &self.failed {
            return Err(BridgeError::Protocol(detail.clone()));
        }
        if self.closed {
            return Err(BridgeError::Protocol(
                "plugin host has been shut down".to_string(),
            ));
        }
        if self.child.is_some() {
            return Ok(());
        }
        self.spawn()
    }

    fn write_frame(&mut self, value: &Value) -> Result<(), BridgeError> {
        let mut line = canonical(value);
        line.push('\n');
        let max_frame = self.config.policy.max_frame_bytes;
        if line.len().saturating_sub(1) > max_frame {
            let detail = format!("request frame exceeds {}", frame_limit_label(max_frame));
            return Err(self.protocol_failure(detail));
        }
        let write_result = match self.stdin.as_mut() {
            Some(stdin) => stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()),
            None => return Err(self.protocol_failure("plugin host stdin is closed".to_string())),
        };
        if let Err(err) = write_result {
            return Err(self.protocol_failure(format!("failed to write to plugin host: {err}")));
        }
        Ok(())
    }

    fn protocol_failure(&mut self, detail: impl Into<String>) -> BridgeError {
        let detail = detail.into();
        self.failed = Some(detail.clone());
        self.kill_and_cleanup();
        BridgeError::Protocol(detail)
    }

    /// Abort the sidecar after a deeper protocol violation detected by the
    /// plugin layer (for example a malformed invoke result shape).
    pub(crate) fn fail_protocol(&mut self, detail: impl Into<String>) -> BridgeError {
        self.protocol_failure(detail)
    }

    fn kill_and_cleanup(&mut self) {
        self.stdin.take();
        if let Some(pid) = self.child_pid {
            kill_process_group(pid);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.child_pid = None;
        self.rx.take();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        deadline_s: u64,
    ) -> Result<(Result<Value, RpcError>, Vec<CommandReceipt>), BridgeError> {
        self.ensure_started()?;
        self.next_id += 1;
        let request_id = format!("h{}", self.next_id);
        let mut request = Map::new();
        request.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
        request.insert("id".to_string(), Value::String(request_id.clone()));
        request.insert("method".to_string(), Value::String(method.to_string()));
        request.insert("params".to_string(), params);
        self.write_frame(&Value::Object(request))?;

        let deadline = Instant::now() + Duration::from_secs(deadline_s);
        let mut issued: Vec<CommandReceipt> = Vec::new();

        loop {
            let remaining = match deadline.checked_duration_since(Instant::now()) {
                Some(remaining) if !remaining.is_zero() => remaining,
                _ => return Err(self.protocol_failure("request timed out")),
            };
            let event = {
                let rx = match self.rx.as_ref() {
                    Some(rx) => rx,
                    None => {
                        return Err(
                            self.protocol_failure("plugin host reader is not running".to_string())
                        )
                    }
                };
                match rx.recv_timeout(remaining) {
                    Ok(event) => event,
                    Err(RecvTimeoutError::Timeout) => {
                        return Err(self.protocol_failure("request timed out"))
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(self.protocol_failure(
                            "plugin host reader stopped unexpectedly".to_string(),
                        ))
                    }
                }
            };
            let bytes = match event {
                ReaderEvent::Frame(bytes) => bytes,
                ReaderEvent::Error(detail) => return Err(self.protocol_failure(detail)),
            };
            let text = match std::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(_) => return Err(self.protocol_failure("frame is not valid UTF-8".to_string())),
            };
            if text.trim().is_empty() {
                continue;
            }
            let value: Value = match serde_json::from_str(text) {
                Ok(value) => value,
                Err(err) => return Err(self.protocol_failure(format!("malformed JSON: {err}"))),
            };
            let obj = match value.as_object() {
                Some(obj) => obj,
                None => {
                    return Err(self.protocol_failure("frame must be a JSON object".to_string()))
                }
            };
            if let Some(key) = obj.keys().find(|key| {
                !matches!(
                    key.as_str(),
                    "jsonrpc" | "id" | "method" | "params" | "result" | "error"
                )
            }) {
                return Err(self.protocol_failure(format!("unexpected frame field: '{key}'")));
            }
            if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                return Err(self.protocol_failure("invalid jsonrpc version in frame".to_string()));
            }
            if obj.contains_key("method") {
                if obj.contains_key("result") || obj.contains_key("error") {
                    return Err(self.protocol_failure(
                        "request frame must not include result or error".to_string(),
                    ));
                }
                let method_name = match obj.get("method").and_then(Value::as_str) {
                    Some(name) => name.to_string(),
                    None => {
                        return Err(
                            self.protocol_failure("request method must be a string".to_string())
                        )
                    }
                };
                if method_name != "host.exec" {
                    return Err(self.protocol_failure(format!(
                        "unexpected plugin host method: '{method_name}'"
                    )));
                }
                let callback_id = match obj.get("id") {
                    Some(value) if value.is_string() || value.is_number() => value.clone(),
                    _ => {
                        return Err(self.protocol_failure(
                            "host.exec request is missing a valid id".to_string(),
                        ))
                    }
                };
                let params = match obj.get("params") {
                    Some(Value::Object(params)) => params.clone(),
                    _ => {
                        return Err(self.protocol_failure(
                            "host.exec request params must be an object".to_string(),
                        ))
                    }
                };
                match params.get("invoke_id").and_then(Value::as_str) {
                    Some(invoke_id) if invoke_id == request_id => {}
                    _ => {
                        return Err(self.protocol_failure(
                            "host.exec invoke_id does not match in-flight request".to_string(),
                        ))
                    }
                }
                let outcome = self.broker_exec(&params, deadline)?;
                let response = match outcome {
                    ExecOutcome::Receipt(receipt) => {
                        let mut result = Map::new();
                        result.insert("receipt".to_string(), receipt.to_value());
                        issued.push(receipt);
                        rpc_result_frame(callback_id, Value::Object(result))
                    }
                    ExecOutcome::Denied(denial) => {
                        rpc_error_frame(callback_id, denial.code, &denial.message, denial.data)
                    }
                };
                self.write_frame(&response)?;
                continue;
            }

            // Response to our in-flight request.
            if obj.contains_key("params") {
                return Err(
                    self.protocol_failure("response frame must not include params".to_string())
                );
            }
            match obj.get("id") {
                Some(Value::String(resp_id)) if resp_id == &request_id => {}
                Some(other) => {
                    return Err(self.protocol_failure(format!(
                        "response id mismatch: expected '{request_id}', got {}",
                        canonical(other)
                    )))
                }
                None => {
                    return Err(self.protocol_failure(format!(
                        "response frame is missing id (expected '{request_id}')"
                    )))
                }
            }
            let has_result = obj.contains_key("result");
            let has_error = obj.contains_key("error");
            if has_result == has_error {
                return Err(self.protocol_failure(
                    "response frame must contain exactly one of result/error".to_string(),
                ));
            }
            if has_error {
                let error_obj = match obj.get("error").and_then(Value::as_object) {
                    Some(error_obj) => error_obj,
                    None => {
                        return Err(
                            self.protocol_failure("response error must be an object".to_string())
                        )
                    }
                };
                if let Some(key) = error_obj
                    .keys()
                    .find(|key| !matches!(key.as_str(), "code" | "message" | "data"))
                {
                    return Err(self.protocol_failure(format!("unexpected error field: '{key}'")));
                }
                let code = match error_obj.get("code").and_then(Value::as_i64) {
                    Some(code) => code,
                    None => {
                        return Err(self.protocol_failure(
                            "response error code must be an integer".to_string(),
                        ))
                    }
                };
                let message = match error_obj.get("message").and_then(Value::as_str) {
                    Some(message) => message.to_string(),
                    None => {
                        return Err(self.protocol_failure(
                            "response error message must be a string".to_string(),
                        ))
                    }
                };
                let data = error_obj.get("data").cloned();
                return Ok((
                    Err(RpcError {
                        code,
                        message,
                        data,
                    }),
                    issued,
                ));
            }
            let result = match obj.get("result") {
                Some(Value::Object(result)) => Value::Object(result.clone()),
                _ => {
                    return Err(
                        self.protocol_failure("response result must be a JSON object".to_string())
                    )
                }
            };
            return Ok((Ok(result), issued));
        }
    }

    /// Internal broker policy + execution for one `host.exec` callback.
    fn broker_exec(
        &mut self,
        params: &Map<String, Value>,
        deadline: Instant,
    ) -> Result<ExecOutcome, BridgeError> {
        let argv_value = params.get("argv");
        let argv = match argv_value {
            Some(Value::Array(items)) if !items.is_empty() => {
                let mut argv = Vec::with_capacity(items.len());
                let mut all_strings = true;
                for item in items {
                    match item.as_str() {
                        Some(value) => argv.push(value.to_string()),
                        None => {
                            all_strings = false;
                            break;
                        }
                    }
                }
                if all_strings {
                    Some(argv)
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(argv) = argv else {
            let argv_data = match argv_value {
                Some(Value::Array(items)) => Value::Array(items.clone()),
                _ => Value::Array(Vec::new()),
            };
            return Ok(ExecOutcome::Denied(exec_denied(
                "invalid_argv",
                "host.exec denied: argv must be a non-empty array of strings",
                argv_data,
            )));
        };
        let argv_json = Value::Array(argv.iter().cloned().map(Value::String).collect());

        if !self
            .config
            .policy
            .allowed_exec
            .iter()
            .any(|allowed| allowed == &argv[0])
        {
            return Ok(ExecOutcome::Denied(exec_denied(
                "executable_not_allowlisted",
                &format!(
                    "host.exec denied: executable not allowlisted: '{}'",
                    argv[0]
                ),
                argv_json,
            )));
        }

        let mut command_env = self.config.environment.clone();
        let raw_env = params.get("env");
        if !matches!(raw_env, None | Some(Value::Null)) {
            if !self.config.policy.allow_env_override {
                return Ok(ExecOutcome::Denied(exec_denied(
                    "env_override_denied",
                    "host.exec denied: environment override is not allowed by bridge policy",
                    argv_json,
                )));
            }
            let Some(overrides) = raw_env.and_then(Value::as_object) else {
                return Ok(ExecOutcome::Denied(exec_denied(
                    "env_override_denied",
                    "host.exec denied: environment override is not allowed by bridge policy",
                    argv_json,
                )));
            };
            for (key, value) in overrides {
                let Some(value) = value.as_str() else {
                    return Ok(ExecOutcome::Denied(exec_denied(
                        "env_override_denied",
                        "host.exec denied: environment override is not allowed by bridge policy",
                        argv_json,
                    )));
                };
                command_env.insert(key.clone(), value.to_string());
            }
        }

        let workspace = self.config.workspace.clone();
        let raw_cwd = params.get("cwd");
        let (candidate, raw_label) = match raw_cwd {
            None | Some(Value::Null) => {
                (workspace.clone(), workspace.to_string_lossy().into_owned())
            }
            Some(Value::String(raw)) => {
                let path = Path::new(raw);
                let candidate = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    workspace.join(path)
                };
                (candidate, raw.clone())
            }
            Some(other) => {
                let label = python_str(other);
                return Ok(ExecOutcome::Denied(exec_denied(
                    "invalid_cwd",
                    &format!("host.exec denied: invalid cwd: {label}"),
                    argv_json,
                )));
            }
        };
        let canonical_cwd = match fs::canonicalize(&candidate) {
            Ok(path) if path.is_dir() => path,
            _ => {
                return Ok(ExecOutcome::Denied(exec_denied(
                    "invalid_cwd",
                    &format!("host.exec denied: invalid cwd: {raw_label}"),
                    argv_json,
                )))
            }
        };
        if self.config.policy.workspace_containment
            && canonical_cwd != workspace
            && !canonical_cwd.starts_with(&workspace)
        {
            return Ok(ExecOutcome::Denied(exec_denied(
                "cwd_outside_workspace",
                &format!(
                    "host.exec denied: cwd outside workspace: {}",
                    canonical_cwd.display()
                ),
                argv_json,
            )));
        }

        let raw_timeout = params.get("timeout");
        let effective_timeout = match raw_timeout {
            None | Some(Value::Null) => self.config.policy.kernel_timeout_s,
            Some(Value::Number(number)) => match number.as_i64() {
                Some(0) | None => self.config.policy.kernel_timeout_s,
                Some(value) => value,
            },
            Some(_) => self.config.policy.kernel_timeout_s,
        };
        if effective_timeout > self.config.policy.max_timeout_s {
            return Ok(ExecOutcome::Denied(exec_denied(
                "timeout_exceeds_policy",
                &format!(
                    "host.exec denied: timeout {effective_timeout} exceeds bridge policy maximum {}s",
                    self.config.policy.max_timeout_s
                ),
                argv_json,
            )));
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(self.protocol_failure("request timed out"));
        }
        let remaining = deadline.saturating_duration_since(now);
        let exec_timeout = if effective_timeout > 0 {
            let ceil_secs = remaining
                .as_secs()
                .saturating_add(u64::from(remaining.subsec_nanos() > 0));
            let ceil_secs = i64::try_from(ceil_secs).unwrap_or(i64::MAX);
            effective_timeout.min(ceil_secs)
        } else {
            effective_timeout
        };
        let cwd_string = canonical_cwd.to_string_lossy().into_owned();
        let result = run_command(&argv, &cwd_string, exec_timeout, Some(&command_env), None);
        if Instant::now() >= deadline {
            return Err(self.protocol_failure("request timed out"));
        }
        match result {
            Ok(receipt) => Ok(ExecOutcome::Receipt(receipt)),
            Err(err) => Ok(ExecOutcome::Denied(BrokerDenial {
                code: -32011,
                message: err.message().to_string(),
                data: ordered_map(vec![
                    ("kind", Value::String("spawn_failed".to_string())),
                    ("argv", argv_json),
                    ("reason", Value::String("spawn_failed".to_string())),
                ]),
            })),
        }
    }

    pub fn list_plugins(&mut self) -> Result<Value, BridgeError> {
        let deadline_s = self.config.policy.invoke_deadline_s;
        let (outcome, _) = self.request("list_plugins", Value::Object(Map::new()), deadline_s)?;
        outcome.map_err(BridgeError::Rpc)
    }

    pub fn manifest(&mut self, params: Value) -> Result<Value, BridgeError> {
        let deadline_s = self.config.policy.invoke_deadline_s;
        let (outcome, _) = self.request("manifest", params, deadline_s)?;
        outcome.map_err(BridgeError::Rpc)
    }

    pub fn invoke(&mut self, params: Value) -> Result<InvokeOutcome, BridgeError> {
        let deadline_s = self.config.policy.invoke_deadline_s;
        let (outcome, issued) = self.request("invoke", params, deadline_s)?;
        match outcome {
            Ok(result) => Ok(InvokeOutcome { result, issued }),
            Err(err) => Err(BridgeError::Rpc(err)),
        }
    }

    /// Gracefully stop the sidecar (if it was ever spawned), close stdin, wait
    /// up to 5 s, then kill the process group. Safe to call repeatedly and on
    /// an already-failed bridge.
    pub fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        if self.spawned && self.failed.is_none() && self.child.is_some() {
            let _ = self.request("shutdown", Value::Object(Map::new()), 5);
        }
        self.stdin.take();
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = self.child.is_none();
        if !exited {
            if let Some(child) = self.child.as_mut() {
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            exited = true;
                            break;
                        }
                        Ok(None) => {
                            if Instant::now() >= wait_deadline {
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        if !exited {
            if let Some(pid) = self.child_pid {
                kill_process_group(pid);
            }
        }
        if let Some(mut child) = self.child.take() {
            if !exited {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.child_pid = None;
        self.rx.take();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        self.closed = true;
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn ordered_map(entries: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

fn exec_denied(reason: &str, message: &str, argv: Value) -> BrokerDenial {
    BrokerDenial {
        code: -32010,
        message: message.to_string(),
        data: ordered_map(vec![
            ("kind", Value::String("exec_denied".to_string())),
            ("argv", argv),
            ("reason", Value::String(reason.to_string())),
        ]),
    }
}

fn rpc_result_frame(id: Value, result: Value) -> Value {
    ordered_map(vec![
        ("jsonrpc", Value::String("2.0".to_string())),
        ("id", id),
        ("result", result),
    ])
}

fn rpc_error_frame(id: Value, code: i64, message: &str, data: Value) -> Value {
    let error = ordered_map(vec![
        ("code", Value::from(code)),
        ("message", Value::String(message.to_string())),
        ("data", data),
    ]);
    ordered_map(vec![
        ("jsonrpc", Value::String("2.0".to_string())),
        ("id", id),
        ("error", error),
    ])
}

fn frame_limit_label(max_frame: usize) -> String {
    if max_frame == DEFAULT_MAX_FRAME_BYTES {
        "16 MiB".to_string()
    } else {
        format!("{max_frame} bytes")
    }
}

fn read_frames(stdout: ChildStdout, max_frame: usize, tx: Sender<ReaderEvent>) {
    let mut reader = BufReader::new(stdout);
    let mut frame: Vec<u8> = Vec::new();
    loop {
        let mut consume = 0usize;
        let mut completed: Option<Vec<u8>> = None;
        let mut error: Option<String> = None;
        {
            let available = match reader.fill_buf() {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = tx.send(ReaderEvent::Error(format!(
                        "plugin host stdout read failed: {err}"
                    )));
                    return;
                }
            };
            if available.is_empty() {
                if frame.is_empty() {
                    error = Some("plugin host closed stdout unexpectedly".to_string());
                } else {
                    error =
                        Some("plugin host closed stdout with an unterminated frame".to_string());
                }
            } else if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
                if frame.len() + pos > max_frame {
                    error = Some(format!("frame exceeds {}", frame_limit_label(max_frame)));
                } else {
                    frame.extend_from_slice(&available[..pos]);
                    completed = Some(std::mem::take(&mut frame));
                    consume = pos + 1;
                }
            } else {
                let len = available.len();
                if frame.len() + len > max_frame {
                    error = Some(format!("frame exceeds {}", frame_limit_label(max_frame)));
                } else {
                    frame.extend_from_slice(available);
                    consume = len;
                }
            }
        }
        if let Some(detail) = error {
            let _ = tx.send(ReaderEvent::Error(detail));
            return;
        }
        if consume > 0 {
            reader.consume(consume);
        }
        if let Some(content) = completed {
            if tx.send(ReaderEvent::Frame(content)).is_err() {
                return;
            }
        }
    }
}

fn drain_stderr(stderr: ChildStderr, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut reader = BufReader::new(stderr);
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if let Ok(mut guard) = tail.lock() {
                    for byte in &buffer[..count] {
                        if guard.len() >= STDERR_TAIL_BYTES {
                            guard.pop_front();
                        }
                        guard.push_back(*byte);
                    }
                }
            }
            Err(_) => break,
        }
    }
}

fn kill_process_group(pid: u32) {
    if pid == 0 || pid > i32::MAX as u32 {
        return;
    }
    // SAFETY: `pid` is the process-group leader of the sidecar spawned with
    // `process_group(0)`; `-pid` delivers SIGKILL to that process group only
    // and touches no Rust memory. This is required by the bridge protocol to
    // tear down the sidecar and any descendants on failure/shutdown.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}
