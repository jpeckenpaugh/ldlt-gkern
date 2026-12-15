//! Runner process management: clean env, process group, reader threads,
//! bounded NDJSON frames, stderr tail, deadline kill and reaping.
//!
//! The host owns one runner process per scenario. The runner is started in its
//! own process group so a wall-timeout or protocol kill terminates the runner
//! and any descendants it might have created. Reaping is unconditional: no
//! orphan processes are left behind.

use crate::protocol::{read_limited_line, ReadLine};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const CLEAN_PATH: &str = "/usr/bin:/bin";
const STDERR_TAIL_BYTES: usize = 4096;

/// Minimal secret-free environment for runner and compile-helper processes.
pub fn clean_runner_env(runner_home: &Path, runner_tmp: &Path) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), CLEAN_PATH.to_string());
    env.insert("LC_ALL".to_string(), "C".to_string());
    env.insert("LANG".to_string(), "C".to_string());
    env.insert("TZ".to_string(), "UTC".to_string());
    env.insert(
        "HOME".to_string(),
        runner_home.to_string_lossy().into_owned(),
    );
    env.insert(
        "TMPDIR".to_string(),
        runner_tmp.to_string_lossy().into_owned(),
    );
    env
}

/// Minimal environment for short-lived compile-check helpers. No session env,
/// no model/LLM configuration, no secrets.
pub fn clean_tool_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), CLEAN_PATH.to_string());
    env.insert("LC_ALL".to_string(), "C".to_string());
    env.insert("LANG".to_string(), "C".to_string());
    env.insert("TZ".to_string(), "UTC".to_string());
    env
}

/// Resolve a path to an absolute, lexically-normalized path without resolving
/// the final symlink (important for Python venv executables).
pub fn absolute_lexical(path: &Path) -> PathBuf {
    let base = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::Prefix(_) => out.push(comp.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn is_executable_file(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

fn search_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(name)
        } else {
            dir.join(name)
        };
        if is_executable_file(&candidate) {
            return Some(absolute_lexical(&candidate).to_string_lossy().into_owned());
        }
    }
    None
}

fn resolve_candidate(candidate: &str, label: &str, hint: &str) -> Result<String, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} runtime is empty; {hint}"));
    }
    if trimmed.contains('/') {
        let abs = absolute_lexical(Path::new(trimmed));
        if !is_executable_file(&abs) {
            return Err(format!(
                "{label} runtime not found or not executable: {} ({hint})",
                abs.display()
            ));
        }
        return Ok(abs.to_string_lossy().into_owned());
    }
    search_path(trimmed)
        .ok_or_else(|| format!("{label} executable '{trimmed}' not found on PATH; {hint}"))
}

/// JS executable resolution: `--node` > `GKH_NODE` > `node` on PATH.
pub fn resolve_node_executable(explicit: Option<&str>) -> Result<String, String> {
    let candidate = explicit
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GKH_NODE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "node".to_string());
    resolve_candidate(
        &candidate,
        "node",
        "set --node, GKH_NODE, or put node on PATH",
    )
}

fn default_python_path() -> PathBuf {
    absolute_lexical(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("grounded-kernel")
            .join(".venv")
            .join("bin")
            .join("python"),
    )
}

/// Python executable resolution: `--python` > `GKH_PYTHON` >
/// `<repo>/grounded-kernel/.venv/bin/python`.
pub fn resolve_python_executable(explicit: Option<&str>) -> Result<String, String> {
    if let Some(candidate) = explicit
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GKH_PYTHON")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
    {
        return resolve_candidate(&candidate, "python", "set --python or GKH_PYTHON");
    }
    let path = default_python_path();
    if !is_executable_file(&path) {
        return Err(format!(
            "python runtime not found at {} (set --python or GKH_PYTHON)",
            path.display()
        ));
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Runtimes directory resolution: `--runtimes-dir` > `GKH_RUNTIMES_DIR` >
/// `<CARGO_MANIFEST_DIR>/../runtimes`, made absolute.
pub fn resolve_runtimes_dir(explicit: Option<&str>) -> Result<PathBuf, String> {
    let default = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtimes");
    let candidate = explicit
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GKH_RUNTIMES_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .map(PathBuf::from)
        .unwrap_or(default);
    let abs = absolute_lexical(&candidate);
    let canonical = std::fs::canonicalize(&abs)
        .map_err(|e| format!("runtimes directory not found: {} ({e})", abs.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "runtimes path is not a directory: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

/// Spawn a short-lived process, optionally writing stdin, and capture output.
/// Uses the Phase 2 spawn lock to serialize process creation from a
/// multi-threaded host (macOS fork/atfork safety).
pub fn run_captured(
    executable: &str,
    args: &[String],
    env: &HashMap<String, String>,
    cwd: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
) -> Result<Output, String> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    let mut child = gkh_core_rs::receipts::spawn_command(&mut command)
        .map_err(|e| format!("spawn {executable}: {e}"))?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(bytes)
                .map_err(|e| format!("write stdin to {executable}: {e}"))?;
        }
    }
    child
        .wait_with_output()
        .map_err(|e| format!("wait for {executable}: {e}"))
}

/// Spawn parameters for a code-mode runner.
pub struct RuntimeSpec {
    pub executable: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
    pub max_frame_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    Line(Vec<u8>),
    TooLarge,
    Eof,
    IoError(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecvOutcome {
    Event(RunnerEvent),
    Timeout,
    Disconnected,
}

/// A spawned runner with stdout/stderr reader threads and a bounded event
/// channel. All protocol writes happen on the host main thread.
pub struct Runtime {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<RunnerEvent>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    pid: u32,
    next_host_id: u64,
    reaped: bool,
}

impl Runtime {
    pub fn spawn(spec: RuntimeSpec) -> Result<Self, String> {
        let mut command = Command::new(&spec.executable);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // New process group/session leader: pgid == child pid. Timeout and
        // protocol kills signal the whole group, not just the direct child.
        command.process_group(0);
        let mut child = gkh_core_rs::receipts::spawn_command(&mut command)
            .map_err(|e| format!("spawn {}: {e}", spec.executable))?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "runner stdin pipe unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "runner stdout pipe unavailable".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "runner stderr pipe unavailable".to_string())?;

        let (tx, rx) = mpsc::channel();
        let max_frame_bytes = spec.max_frame_bytes;
        let stdout_thread = thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            loop {
                match read_limited_line(&mut reader, max_frame_bytes) {
                    Ok(ReadLine::Line(bytes)) => {
                        if tx.send(RunnerEvent::Line(bytes)).is_err() {
                            return;
                        }
                    }
                    Ok(ReadLine::TooLarge) => {
                        let _ = tx.send(RunnerEvent::TooLarge);
                        return;
                    }
                    Ok(ReadLine::Eof) => {
                        let _ = tx.send(RunnerEvent::Eof);
                        return;
                    }
                    Err(err) => {
                        let _ = tx.send(RunnerEvent::IoError(err.to_string()));
                        return;
                    }
                }
            }
        });

        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let stderr_tail_thread = Arc::clone(&stderr_tail);
        let stderr_thread = thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stderr);
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(n) => {
                        let mut tail = match stderr_tail_thread.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        tail.extend_from_slice(&chunk[..n]);
                        if tail.len() > STDERR_TAIL_BYTES {
                            let excess = tail.len() - STDERR_TAIL_BYTES;
                            tail.drain(..excess);
                        }
                    }
                    Err(_) => return,
                }
            }
        });

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            stderr_tail,
            pid,
            next_host_id: 0,
            reaped: false,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Send a host→runner request and return its id (monotonic from 1).
    pub fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_host_id += 1;
        let id = self.next_host_id;
        let frame = crate::protocol::request(id, method, params);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "runner stdin closed".to_string())?;
        crate::protocol::write_json_line(stdin, &frame)
            .map_err(|e| format!("write {method} request to runner: {e}"))?;
        Ok(id)
    }

    /// Write an arbitrary protocol value (used for k.call responses) as one
    /// compact NDJSON frame.
    pub fn send_value(&mut self, value: &Value) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "runner stdin closed".to_string())?;
        crate::protocol::write_json_line(stdin, value)
            .map_err(|e| format!("write frame to runner: {e}"))
    }

    /// Wait for the next runner event, bounded by `deadline`.
    pub fn recv_until(&self, deadline: Instant) -> RecvOutcome {
        let now = Instant::now();
        if now >= deadline {
            return RecvOutcome::Timeout;
        }
        match self.rx.recv_timeout(deadline - now) {
            Ok(event) => RecvOutcome::Event(event),
            Err(RecvTimeoutError::Timeout) => RecvOutcome::Timeout,
            Err(RecvTimeoutError::Disconnected) => RecvOutcome::Disconnected,
        }
    }

    /// Try to observe runner exit without blocking. Reaps the child if it has
    /// exited. Returns true when the child is gone.
    pub fn poll_exit(&mut self) -> bool {
        if self.reaped {
            return true;
        }
        let Some(child) = self.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(_status)) => {
                self.child = None;
                self.stdin.take();
                self.reaped = true;
                true
            }
            Ok(None) => false,
            Err(_) => false,
        }
    }

    /// Wait up to `timeout` for the runner to exit; reaps it when observed.
    pub fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.poll_exit() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline - now;
            thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }

    /// SIGKILL the runner process group (if the child has not been reaped),
    /// then reap and join reader threads. Unconditional cleanup path.
    pub fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            // SAFETY: `kill(2)` is called with a negated pgid that was created
            // by `process_group(0)` at spawn; the child has not been reaped, so
            // the pid (and therefore the pgid) cannot have been recycled. The
            // return value is intentionally ignored: ESRCH means the group is
            // already gone. No memory is dereferenced.
            unsafe {
                libc::kill(-(self.pid as i32), libc::SIGKILL);
            }
            self.stdin.take();
            let _ = child.wait();
            self.reaped = true;
        } else {
            self.stdin.take();
        }
        self.join_threads();
    }

    /// Join stdout/stderr reader threads after the child is gone or killed.
    pub fn join_threads(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    /// Last 4096 bytes of runner stderr, lossy UTF-8 (diagnostics only).
    pub fn stderr_tail(&self) -> String {
        let tail = match self.stderr_tail.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        String::from_utf8_lossy(&tail).into_owned()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn absolute_lexical_collapses_dotdot_without_symlink_resolution() {
        let p = absolute_lexical(Path::new("/tmp/a/../b/./c"));
        assert_eq!(p, PathBuf::from("/tmp/b/c"));
    }

    #[test]
    fn clean_env_has_no_inherited_secrets() {
        std::env::set_var("GKH_TEST_SECRET", "xyz");
        let env = clean_runner_env(Path::new("/tmp/home"), Path::new("/tmp/tmp"));
        assert!(!env.contains_key("GKH_TEST_SECRET"));
        assert_eq!(env.get("PATH").map(String::as_str), Some(CLEAN_PATH));
    }

    #[test]
    fn captures_stdout_and_stderr_of_real_tool() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_captured(
            "/bin/sh",
            &["-c".to_string(), "cat; printf err >&2".to_string()],
            &clean_tool_env(),
            Some(dir.path()),
            Some(b"hello".as_slice()),
        )
        .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, b"hello");
        assert_eq!(out.stderr, b"err");
        let _ = fs::metadata(dir.path());
    }

    #[test]
    fn kills_process_group_and_reaps() {
        // Real child that creates a grandchild in the same process group and
        // never exits on its own. `kill_and_reap` must terminate both.
        let dir = tempfile::tempdir().unwrap();
        let spec = RuntimeSpec {
            executable: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "sleep 30 & echo $! > grandchild.pid; sleep 30".to_string(),
            ],
            env: clean_tool_env(),
            cwd: dir.path().to_path_buf(),
            max_frame_bytes: 1024,
        };
        let mut runtime = Runtime::spawn(spec).unwrap();
        let pid = runtime.pid();
        // Wait for the grandchild pid file.
        let pid_file = dir.path().join("grandchild.pid");
        let start = Instant::now();
        while !pid_file.exists() && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(5));
        }
        let grandchild: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid > 0);
        runtime.kill_and_reap();
        // Both pids must be gone (kill(pid, 0) => ESRCH) shortly after reap.
        let mut gone = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            // SAFETY: signal 0 only probes liveness; no memory is accessed and
            // the pids are read from this test's own spawned process tree.
            let parent_alive = unsafe { libc::kill(pid as i32, 0) } == 0;
            let child_alive = unsafe { libc::kill(grandchild, 0) } == 0;
            if !parent_alive && !child_alive {
                gone = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(gone, "process group survived kill_and_reap");
    }
}
