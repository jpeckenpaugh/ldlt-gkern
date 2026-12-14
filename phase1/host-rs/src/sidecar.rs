//! JSON-RPC 2.0 sidecar transport (PROTOCOL.md §3.1).

use crate::error::{
    normalize_adapter_error, HostError, ERROR_PROTOCOL_ERROR, ERROR_TIMEOUT, ERROR_UNAVAILABLE,
};
use crate::exec::{exec_broker, parse_exec_params, ExecError, HostContext};
use crate::policy::Descriptor;
use crate::receipt::canonical_json;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_LINE_BYTES: usize = 8_388_608;
const STDERR_CAPTURE_CAP: usize = 65_536;

enum ReaderMsg {
    Line(Vec<u8>),
    FramingError(String),
    Eof,
}

fn stdout_reader_thread(stdout: ChildStdout, tx: mpsc::Sender<ReaderMsg>) {
    let mut reader = BufReader::new(stdout);
    let mut line: Vec<u8> = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(a) => a,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let _ = tx.send(ReaderMsg::Eof);
                return;
            }
        };
        if available.is_empty() {
            if !line.is_empty() {
                if line.len() > MAX_LINE_BYTES {
                    let _ = tx.send(ReaderMsg::FramingError(format!(
                        "adapter line exceeded {} bytes",
                        MAX_LINE_BYTES
                    )));
                } else {
                    let _ = tx.send(ReaderMsg::Line(std::mem::take(&mut line)));
                }
            }
            let _ = tx.send(ReaderMsg::Eof);
            return;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if line.len() + pos > MAX_LINE_BYTES {
                let _ = tx.send(ReaderMsg::FramingError(format!(
                    "adapter line exceeded {} bytes",
                    MAX_LINE_BYTES
                )));
                return;
            }
            line.extend_from_slice(&available[..pos]);
            let consume = pos + 1;
            reader.consume(consume);
            let _ = tx.send(ReaderMsg::Line(std::mem::take(&mut line)));
        } else {
            if line.len() + available.len() > MAX_LINE_BYTES {
                let _ = tx.send(ReaderMsg::FramingError(format!(
                    "adapter line exceeded {} bytes",
                    MAX_LINE_BYTES
                )));
                return;
            }
            line.extend_from_slice(available);
            let n = available.len();
            reader.consume(n);
        }
    }
}

fn stderr_reader_thread(stderr: std::process::ChildStderr, buf: Arc<Mutex<Vec<u8>>>) {
    let mut reader = BufReader::new(stderr);
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if let Ok(mut guard) = buf.lock() {
                    if guard.len() < STDERR_CAPTURE_CAP {
                        let take = (STDERR_CAPTURE_CAP - guard.len()).min(n);
                        guard.extend_from_slice(&chunk[..take]);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

pub struct SidecarClient {
    child: Child,
    pid: u32,
    stdin: Option<ChildStdin>,
    rx: Receiver<ReaderMsg>,
    _reader_handle: Option<JoinHandle<()>>,
    _stderr_handle: Option<JoinHandle<()>>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    next_id: u64,
    alive: bool,
    current_request_id: u64,
    current_deadline: Option<Instant>,
    current_invoke_timeout_ms: Option<u64>,
}

impl SidecarClient {
    pub fn spawn(descriptor: &Descriptor) -> Result<SidecarClient, HostError> {
        let command = descriptor.command.as_ref().ok_or_else(|| {
            HostError::new(ERROR_UNAVAILABLE, "sidecar descriptor has no command")
        })?;
        if command.is_empty() {
            return Err(HostError::new(
                ERROR_UNAVAILABLE,
                "sidecar command is empty",
            ));
        }
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .current_dir(&descriptor.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| {
            HostError::new(
                ERROR_UNAVAILABLE,
                format!("failed to spawn sidecar '{}': {}", command[0], e),
            )
        })?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel();
        let reader_handle = stdout.map(|out| {
            thread::spawn(move || stdout_reader_thread(out, tx))
        });
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_clone = Arc::clone(&stderr_buf);
        let stderr_handle = stderr.map(|err| thread::spawn(move || stderr_reader_thread(err, stderr_clone)));
        Ok(SidecarClient {
            child,
            pid,
            stdin,
            rx,
            _reader_handle: reader_handle,
            _stderr_handle: stderr_handle,
            stderr_buf,
            next_id: 1,
            alive: true,
            current_request_id: 0,
            current_deadline: None,
            current_invoke_timeout_ms: None,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_alive(&mut self) -> bool {
        if !self.alive {
            return false;
        }
        match self.child.try_wait() {
            Ok(Some(_)) => {
                self.alive = false;
                self.stdin = None;
                false
            }
            Ok(None) => true,
            Err(_) => false,
        }
    }

    pub fn stderr_snippet(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    fn kill_group(&mut self) {
        if self.alive {
            unsafe {
                libc::kill(-(self.pid as i32), libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.alive = false;
        }
        self.stdin = None;
    }

    fn send_value(&mut self, value: &Value) -> Result<(), HostError> {
        let stdin = match self.stdin.as_mut() {
            Some(s) => s,
            None => {
                return Err(HostError::new(
                    ERROR_PROTOCOL_ERROR,
                    "adapter stdin is closed",
                ))
            }
        };
        let mut bytes = canonical_json(value);
        bytes.push(b'\n');
        if let Err(e) = stdin.write_all(&bytes).and_then(|_| stdin.flush()) {
            self.kill_group();
            return Err(HostError::new(
                ERROR_PROTOCOL_ERROR,
                format!("failed to write to adapter: {}", e),
            ));
        }
        Ok(())
    }

    pub fn send_cancel(&mut self, request_id: u64) {
        if !self.alive {
            return;
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "cancel",
            "params": {"id": request_id},
        });
        let _ = self.send_value(&msg);
    }

    fn handle_adapter_line(&mut self, bytes: &[u8], ctx: &mut HostContext) -> LineAction {
        let mut line = bytes;
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            return LineAction::Continue;
        }
        let text = match std::str::from_utf8(line) {
            Ok(t) => t,
            Err(e) => {
                return LineAction::ProtocolError(format!("adapter sent invalid UTF-8: {}", e));
            }
        };
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                return LineAction::ProtocolError(format!(
                    "adapter emitted non-JSON / malformed line: {}",
                    e
                ));
            }
        };
        let obj = match value.as_object() {
            Some(o) => o,
            None => {
                return LineAction::ProtocolError("adapter message must be a JSON object".into());
            }
        };
        match obj.get("jsonrpc").and_then(|v| v.as_str()) {
            Some("2.0") => {}
            _ => {
                return LineAction::ProtocolError(
                    "adapter message missing or invalid jsonrpc:'2.0'".into(),
                );
            }
        }
        let method_val = obj.get("method");
        if let Some(method_val) = method_val {
            let method = match method_val.as_str() {
                Some(m) => m.to_string(),
                None => {
                    return LineAction::ProtocolError("adapter method must be a string".into());
                }
            };
            if !obj.contains_key("id") {
                // Notification from adapter: ignore.
                return LineAction::Continue;
            }
            let id_val = &obj["id"];
            let id_str = match id_val.as_str() {
                Some(s) => s.to_string(),
                None => {
                    return LineAction::ProtocolError(
                        "adapter request id must be a string (e.g. \"cb-1\"); integer/other id is an id collision"
                            .into(),
                    );
                }
            };
            if !id_str.starts_with("cb-") || id_str.len() <= 3 || !id_str[3..].chars().all(|c| c.is_ascii_digit()) {
                return LineAction::ProtocolError(format!(
                    "adapter request id '{}' is not of the form \"cb-<n>\"",
                    id_str
                ));
            }
            let params = obj.get("params").cloned().unwrap_or(Value::Null);
            if method != "host/exec" {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id_val.clone(),
                    "error": {
                        "code": -32601,
                        "message": "UNKNOWN_METHOD: unknown callback method",
                        "data": {"code": "UNKNOWN_METHOD"}
                    }
                });
                if let Err(e) = self.send_value(&resp) {
                    return LineAction::ProtocolError(e.message);
                }
                return LineAction::Continue;
            }
            // Malformed host/exec params -> -32602 INVALID_ARGS (no event).
            if let Err(err) = parse_exec_params(&params) {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id_val.clone(),
                    "error": {
                        "code": -32602,
                        "message": format!("{}: {}", err.code, err.message),
                        "data": {"code": err.code}
                    }
                });
                if let Err(e) = self.send_value(&resp) {
                    return LineAction::ProtocolError(e.message);
                }
                return LineAction::Continue;
            }
            // Serve the callback synchronously on this loop.
            let deadline = self.current_deadline;
            match exec_broker(ctx, &params, deadline, self.current_invoke_timeout_ms) {
                Ok(receipt) => {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id_val.clone(),
                        "result": {"ok": true, "receipt": receipt}
                    });
                    if let Err(e) = self.send_value(&resp) {
                        return LineAction::ProtocolError(e.message);
                    }
                    LineAction::Continue
                }
                Err(ExecError::Denied(err)) => {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id_val.clone(),
                        "error": {
                            "code": -32001,
                            "message": format!("{}: {}", err.code, err.message),
                            "data": {"code": err.code}
                        }
                    });
                    if let Err(e) = self.send_value(&resp) {
                        return LineAction::ProtocolError(e.message);
                    }
                    LineAction::Continue
                }
                Err(ExecError::InvokeTimeout(_)) => LineAction::InvokeTimeout,
            }
        } else {
            // Response (must not carry method).
            let id_val = match obj.get("id") {
                Some(v) => v,
                None => {
                    return LineAction::ProtocolError("adapter response missing id".into());
                }
            };
            let id = match id_val.as_u64() {
                Some(n) => n,
                None => {
                    return LineAction::ProtocolError(
                        "adapter response id must be a non-negative integer".into(),
                    );
                }
            };
            if id != self.current_request_id {
                eprintln!(
                    "gkh-adapter-host: ignoring adapter response with unknown id {}",
                    id
                );
                return LineAction::Continue;
            }
            let has_result = obj.contains_key("result");
            let has_error = obj.contains_key("error");
            if has_result == has_error {
                return LineAction::ProtocolError(
                    "adapter response must contain exactly one of result/error".into(),
                );
            }
            if has_error {
                let err_obj = match obj["error"].as_object() {
                    Some(o) => o,
                    None => {
                        return LineAction::ProtocolError(
                            "adapter error member must be an object".into(),
                        );
                    }
                };
                let code = match err_obj.get("code").and_then(|v| v.as_i64()) {
                    Some(c) => c,
                    None => {
                        return LineAction::ProtocolError(
                            "adapter JSON-RPC error.code must be an integer".into(),
                        );
                    }
                };
                let message = err_obj
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let data_code = err_obj
                    .get("data")
                    .and_then(|v| v.as_object())
                    .and_then(|o| o.get("code"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                match code {
                    -32700 | -32600 | -32603 | -32602 => {
                        return LineAction::ProtocolError(format!(
                            "adapter JSON-RPC protocol error {}: {}",
                            code,
                            if message.is_empty() { "no message" } else { &message }
                        ));
                    }
                    -32601 => {
                        let dc = data_code.unwrap_or_else(|| "UNKNOWN_METHOD".into());
                        return LineAction::ApplicationError(HostError::new(
                            ERROR_PROTOCOL_ERROR,
                            format!("{}: {}", dc, message),
                        ));
                    }
                    -32000 | -32001 => {
                        if data_code.as_deref() == Some("UNKNOWN_METHOD") {
                            return LineAction::ApplicationError(HostError::new(
                                ERROR_PROTOCOL_ERROR,
                                if message.is_empty() {
                                    "UNKNOWN_METHOD".into()
                                } else {
                                    message
                                },
                            ));
                        }
                        let e = normalize_adapter_error(data_code.as_deref(), &message);
                        return LineAction::ApplicationError(e);
                    }
                    other => {
                        return LineAction::ProtocolError(format!(
                            "adapter JSON-RPC error with unknown code {}",
                            other
                        ));
                    }
                }
            }
            let result = &obj["result"];
            if !result.is_object() {
                return LineAction::ProtocolError(
                    "adapter response result must be a JSON object".into(),
                );
            }
            return LineAction::Result(result.clone());
        }
    }

    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout_ms: u64,
        ctx: &mut HostContext,
    ) -> Result<Value, HostError> {
        self.request_with_deadline(
            method,
            params,
            Instant::now() + Duration::from_millis(timeout_ms),
            None,
            ctx,
        )
    }

    /// Request used for invoke: deadline is an absolute instant and the
    /// remaining wall clock is passed to callbacks for §6 timeout handling.
    pub fn request_invoke(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        invoke_timeout_ms: u64,
        ctx: &mut HostContext,
    ) -> Result<Value, HostError> {
        self.request_with_deadline(
            method,
            params,
            deadline,
            Some(invoke_timeout_ms),
            ctx,
        )
    }

    fn request_with_deadline(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        invoke_timeout_ms: Option<u64>,
        ctx: &mut HostContext,
    ) -> Result<Value, HostError> {
        if !self.is_alive() {
            return Err(HostError::new(
                ERROR_PROTOCOL_ERROR,
                "adapter process is not running",
            ));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.current_request_id = id;
        self.current_deadline = Some(deadline);
        self.current_invoke_timeout_ms = invoke_timeout_ms;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(e) = self.send_value(&request) {
            return Err(e);
        }
        loop {
            let now = Instant::now();
            if now >= deadline {
                self.kill_group();
                return Err(HostError::new(
                    ERROR_TIMEOUT,
                    format!("adapter request '{}' timed out", method),
                ));
            }
            let remaining = deadline.saturating_duration_since(now);
            let msg = match self.rx.recv_timeout(remaining) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    self.kill_group();
                    return Err(HostError::new(
                        ERROR_TIMEOUT,
                        format!("adapter request '{}' timed out", method),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.kill_group();
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        "adapter closed stdout / exited unexpectedly",
                    ));
                }
            };
            match msg {
                ReaderMsg::FramingError(m) => {
                    self.kill_group();
                    return Err(HostError::new(ERROR_PROTOCOL_ERROR, m));
                }
                ReaderMsg::Eof => {
                    self.kill_group();
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        "adapter closed stdout / exited unexpectedly",
                    ));
                }
                ReaderMsg::Line(bytes) => match self.handle_adapter_line(&bytes, ctx) {
                    LineAction::Continue => continue,
                    LineAction::Result(v) => return Ok(v),
                    LineAction::ProtocolError(m) => {
                        self.kill_group();
                        return Err(HostError::new(ERROR_PROTOCOL_ERROR, m));
                    }
                    LineAction::ApplicationError(e) => return Err(e),
                    LineAction::InvokeTimeout => {
                        self.kill_group();
                        return Err(HostError::new(
                            ERROR_TIMEOUT,
                            "invocation timed out while executing host/exec",
                        ));
                    }
                },
            }
        }
    }

    /// Send `shutdown`, wait up to 200 ms for response/exit, then kill group.
    pub fn shutdown(&mut self, ctx: &mut HostContext) -> Duration {
        let start = Instant::now();
        if self.is_alive() {
            let deadline = start + Duration::from_millis(200);
            let _ = self.request_with_deadline("shutdown", json!({}), deadline, None, ctx);
        }
        let remaining = (start + Duration::from_millis(200))
            .saturating_duration_since(Instant::now());
        if !self.wait_exit(remaining) {
            self.kill_group();
        }
        start.elapsed()
    }

    fn wait_exit(&mut self, duration: Duration) -> bool {
        if !self.alive {
            return true;
        }
        let deadline = Instant::now() + duration;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.alive = false;
                    self.stdin = None;
                    return true;
                }
                Ok(None) => {}
                Err(_) => return false,
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            thread::sleep((deadline - now).min(Duration::from_millis(1)));
        }
    }
}

enum LineAction {
    Continue,
    Result(Value),
    ProtocolError(String),
    ApplicationError(HostError),
    InvokeTimeout,
}

impl Drop for SidecarClient {
    fn drop(&mut self) {
        if self.alive {
            self.kill_group();
        }
    }
}
