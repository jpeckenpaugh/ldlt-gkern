//! Shared isolated-workspace test helper for kernel/audit/scenario tests.
#![allow(
    dead_code,
    reason = "shared helper module used across integration test binaries"
)]

use gkh_core_rs::kernel::Kernel;
use gkh_core_rs::scenario::build_session_env;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use tempfile::TempDir;

static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Serialize integration tests in one binary: on macOS, concurrent fork()
/// from one test thread while another thread uses SQLite FFI/other libc
/// one-time initialization triggers a libplatform atfork child crash
/// (`os_once_t is corrupt`) that kills the freshly forked child with SIGKILL.
pub fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct TestEnv {
    pub _temp: TempDir,
    pub root: PathBuf,
    pub ws: PathBuf,
    pub home: PathBuf,
    pub tmp: PathBuf,
    pub bin: PathBuf,
    pub env: HashMap<String, String>,
    pub atheneum: PathBuf,
}

impl TestEnv {
    pub fn new() -> Self {
        Self::with_session_id("ws-session")
    }

    pub fn with_session_id(session_id: &str) -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let root = temp.path().canonicalize().expect("canonical temp root");
        let ws = root.join("ws");
        let home = root.join("home");
        let tmp = root.join("tmp");
        let bin = root.join("bin");
        for dir in [&ws, &home, &tmp, &bin] {
            fs::create_dir_all(dir).expect("create session dir");
        }
        let env = build_session_env(&root.to_string_lossy(), session_id);
        let atheneum = root.join("missing_atheneum.db");
        Self {
            _temp: temp,
            root,
            ws,
            home,
            tmp,
            bin,
            env,
            atheneum,
        }
    }

    pub fn kernel(&self) -> Kernel {
        Kernel::new(
            self.ws.to_string_lossy().into_owned(),
            self.atheneum.clone(),
            "ws-session",
            self.env.clone(),
        )
    }

    pub fn kernel_with_env(&self, env: HashMap<String, String>) -> Kernel {
        Kernel::new(
            self.ws.to_string_lossy().into_owned(),
            self.atheneum.clone(),
            "ws-session",
            env,
        )
    }

    pub fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.ws.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, content).expect("write file");
        path
    }

    pub fn write_exec(&self, dir: &Path, rel: &str, content: &str) -> PathBuf {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, content).expect("write executable");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
}

pub fn keys(value: &serde_json::Value) -> Vec<String> {
    value
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}
