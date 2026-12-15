//! Scenario host: strict input validation, fixture/workspace/session isolation,
//! Phase 2 Kernel ownership, verb whitelist/argument validation/dispatch,
//! budgets, console capture, runner lifecycle, and raw result assembly.
//!
//! The host owns responses, receipts, provenance and all workspace effects.
//! Runners receive no session environment, secrets, workspace path, or kernel
//! objects; they can only ask the host to perform whitelisted kernel calls.

use crate::extract::{extract, CompileTools, ExtractOutcome, Language};
use crate::protocol::{self, PROTOCOL_VERSION};
use crate::result::{snapshot_workspace, truncate_utf8};
use crate::runtime::{
    absolute_lexical, clean_runner_env, resolve_node_executable, resolve_python_executable,
    resolve_runtimes_dir, run_captured, RecvOutcome, RunnerEvent, Runtime, RuntimeSpec,
};
use gkh_core_rs::error::KernelError;
use gkh_core_rs::kernel::Kernel;
use gkh_core_rs::receipts::CommandReceipt;
use gkh_core_rs::responses::Response;
use gkh_core_rs::scenario::build_session_env;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SUPPORTED_VERBS: [&str; 8] = [
    "read",
    "write",
    "patch",
    "edit",
    "exec",
    "search",
    "status",
    "audit_deliverables",
];

const DEFAULT_VERBS: [&str; 8] = SUPPORTED_VERBS;
const INITIALIZE_TIMEOUT_MS: u64 = 5000;
const SHUTDOWN_TIMEOUT_MS: u64 = 500;
const ERROR_MESSAGE_MAX_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct HarnessError(pub String);

impl HarnessError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HarnessError {}

fn err<T>(message: impl Into<String>) -> Result<T, HarnessError> {
    Err(HarnessError::new(message))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    per_call_budget: u64,
    wall_timeout_ms: u64,
    output_cap_bytes: u64,
    max_k_calls: u64,
    max_source_bytes: u64,
    max_frame_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_call_budget: 1200,
            wall_timeout_ms: 10000,
            output_cap_bytes: 16384,
            max_k_calls: 32,
            max_source_bytes: 65536,
            max_frame_bytes: 1048576,
        }
    }
}

#[derive(Clone, Debug)]
struct GitSpec {
    init: bool,
    branch: String,
    commit_message: String,
    commit_all: bool,
}

#[derive(Clone, Debug)]
struct WorkspaceSpec {
    name: String,
    files: Vec<(String, String)>,
    executables: Vec<(String, String)>,
    dirs: Vec<String>,
    git: Option<GitSpec>,
}

#[derive(Clone, Debug)]
struct SessionSpec {
    session_id: String,
    atheneum_db_rel: String,
    env: HashMap<String, String>,
}

#[derive(Clone, Debug)]
enum StepSpec {
    Extract {
        response_text: String,
    },
    Execute {
        source: Option<String>,
        response_text: Option<String>,
        budget: Option<u64>,
        wall_timeout_ms: Option<u64>,
        output_cap_bytes: Option<u64>,
        max_k_calls: Option<u64>,
    },
}

#[derive(Clone, Debug)]
struct Scenario {
    id: String,
    language: Language,
    workspace: WorkspaceSpec,
    session: SessionSpec,
    allowed_verbs: Vec<String>,
    limits: Limits,
    steps: Vec<StepSpec>,
}

// ---------------------------------------------------------------------------
// Input validation (strict, schema semantics)
// ---------------------------------------------------------------------------

fn as_object<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} must be an object"))
}

fn check_keys(map: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{label} has unexpected property {key:?}"));
        }
    }
    Ok(())
}

fn require_string<'a>(
    map: &'a Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a str, String> {
    match map.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(format!("{label}.{key} must be a string")),
        None => Err(format!("{label}.{key} is required")),
    }
}

fn opt_string(map: &Map<String, Value>, key: &str, label: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{label}.{key} must be a string")),
    }
}

fn limit_value(
    map: &Map<String, Value>,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, String> {
    match map.get(key) {
        None => Ok(default),
        Some(value) => {
            let n = value
                .as_i64()
                .ok_or_else(|| format!("limits.{key} must be an integer"))?;
            if n < min as i64 || n > max as i64 {
                return Err(format!("limits.{key} must be between {min} and {max}"));
            }
            Ok(n as u64)
        }
    }
}

fn step_override(
    map: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    match map.get(key) {
        None => Ok(None),
        Some(value) => {
            let n = value
                .as_i64()
                .ok_or_else(|| format!("step {key} must be an integer"))?;
            if n < min as i64 || n > max as i64 {
                return Err(format!("step {key} must be between {min} and {max}"));
            }
            Ok(Some(n as u64))
        }
    }
}

fn valid_scenario_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn valid_workspace_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

fn valid_safe_rel_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') {
        return false;
    }
    if !path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '/' | '-'))
    {
        return false;
    }
    !path.split('/').any(|component| component == "..")
}

fn parse_string_map(value: &Value, label: &str) -> Result<Vec<(String, String)>, String> {
    let map = as_object(value, label)?;
    let mut out = Vec::with_capacity(map.len());
    for (rel, content) in map {
        if !valid_safe_rel_path(rel) {
            return Err(format!(
                "{label} path {rel:?} is not a safe workspace-relative path"
            ));
        }
        let text = content
            .as_str()
            .ok_or_else(|| format!("{label}.{rel} must be a string"))?;
        out.push((rel.clone(), text.to_string()));
    }
    Ok(out)
}

fn validate_input(value: &Value) -> Result<Scenario, String> {
    let root = as_object(value, "input")?;
    check_keys(
        root,
        &[
            "schema_version",
            "id",
            "description",
            "language",
            "workspace",
            "session",
            "allowed_verbs",
            "allow_plugins",
            "limits",
            "steps",
        ],
        "input",
    )?;
    match root.get("schema_version").and_then(Value::as_str) {
        Some(crate::INPUT_SCHEMA_VERSION) => {}
        Some(_) => return Err("input.schema_version must be 'gkh-codemode-input/1.0'".to_string()),
        None => return Err("input.schema_version is required".to_string()),
    }
    let id = require_string(root, "id", "input")?.to_string();
    if !valid_scenario_id(&id) {
        return Err(format!(
            "input.id {id:?} does not match ^[a-z0-9][a-z0-9_-]*$"
        ));
    }
    if let Some(description) = opt_string(root, "description", "input")? {
        if description.is_empty() {
            return Err("input.description must be non-empty".to_string());
        }
    }
    let language = match root.get("language").and_then(Value::as_str) {
        Some("javascript") => Language::JavaScript,
        Some("python") => Language::Python,
        Some(_) => return Err("input.language must be 'javascript' or 'python'".to_string()),
        None => return Err("input.language is required".to_string()),
    };
    if let Some(plugins) = root.get("allow_plugins") {
        match plugins {
            Value::Bool(false) => {}
            Value::Bool(true) => {
                return Err(
                    "UnsupportedFeature: allow_plugins=true is not supported in Phase 3; plugins are disabled"
                        .to_string(),
                )
            }
            _ => {
                return Err(
                    "UnsupportedFeature: allow_plugins must be false in Phase 3".to_string()
                )
            }
        }
    }

    let workspace_value = root
        .get("workspace")
        .ok_or_else(|| "input.workspace is required".to_string())?;
    let workspace_map = as_object(workspace_value, "input.workspace")?;
    check_keys(
        workspace_map,
        &["name", "files", "executables", "dirs", "git"],
        "input.workspace",
    )?;
    let workspace_name = match workspace_map.get("name") {
        None => "ws".to_string(),
        Some(Value::String(name)) => name.clone(),
        Some(_) => return Err("input.workspace.name must be a string".to_string()),
    };
    if !valid_workspace_name(&workspace_name) {
        return Err(format!(
            "input.workspace.name {workspace_name:?} must match ^[A-Za-z0-9_.-]+$ (and not '.' or '..')"
        ));
    }
    let files = match workspace_map.get("files") {
        None => Vec::new(),
        Some(value) => parse_string_map(value, "input.workspace.files")?,
    };
    let executables = match workspace_map.get("executables") {
        None => Vec::new(),
        Some(value) => parse_string_map(value, "input.workspace.executables")?,
    };
    let dirs = match workspace_map.get("dirs") {
        None => Vec::new(),
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| "input.workspace.dirs must be an array".to_string())?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let rel = item
                    .as_str()
                    .ok_or_else(|| "input.workspace.dirs items must be strings".to_string())?;
                if !valid_safe_rel_path(rel) {
                    return Err(format!(
                        "input.workspace.dirs path {rel:?} is not a safe workspace-relative path"
                    ));
                }
                out.push(rel.to_string());
            }
            out
        }
    };
    let git = match workspace_map.get("git") {
        None => None,
        Some(value) => {
            let map = as_object(value, "input.workspace.git")?;
            check_keys(
                map,
                &["init", "branch", "commit_message", "commit_all"],
                "input.workspace.git",
            )?;
            let init = match map.get("init") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("input.workspace.git.init must be a boolean".to_string()),
            };
            let branch = match map.get("branch") {
                None => "main".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err("input.workspace.git.branch must be a string".to_string()),
            };
            let commit_message = match map.get("commit_message") {
                None => "initial fixture".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => {
                    return Err("input.workspace.git.commit_message must be a string".to_string())
                }
            };
            let commit_all = match map.get("commit_all") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return Err("input.workspace.git.commit_all must be a boolean".to_string())
                }
            };
            Some(GitSpec {
                init,
                branch,
                commit_message,
                commit_all,
            })
        }
    };
    let workspace = WorkspaceSpec {
        name: workspace_name,
        files,
        executables,
        dirs,
        git,
    };

    let session_value = root
        .get("session")
        .ok_or_else(|| "input.session is required".to_string())?;
    let session_map = as_object(session_value, "input.session")?;
    check_keys(
        session_map,
        &["session_id", "atheneum_db_rel", "env"],
        "input.session",
    )?;
    let session_id = require_string(session_map, "session_id", "input.session")?.to_string();
    if session_id.is_empty() {
        return Err("input.session.session_id must be non-empty".to_string());
    }
    let atheneum_db_rel = match session_map.get("atheneum_db_rel") {
        None => "missing_atheneum.db".to_string(),
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::String(_)) => {
            return Err("input.session.atheneum_db_rel must be non-empty".to_string())
        }
        Some(_) => return Err("input.session.atheneum_db_rel must be a string".to_string()),
    };
    let mut session_env = HashMap::new();
    if let Some(value) = session_map.get("env") {
        let map = as_object(value, "input.session.env")?;
        for (key, val) in map {
            let text = val
                .as_str()
                .ok_or_else(|| format!("input.session.env.{key} must be a string"))?;
            session_env.insert(key.clone(), text.to_string());
        }
    }
    let session = SessionSpec {
        session_id,
        atheneum_db_rel,
        env: session_env,
    };

    let allowed_verbs = match root.get("allowed_verbs") {
        None => DEFAULT_VERBS.iter().map(|v| (*v).to_string()).collect(),
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| "input.allowed_verbs must be an array".to_string())?;
            if items.is_empty() || items.len() > 8 {
                return Err("input.allowed_verbs must contain 1..8 verbs".to_string());
            }
            let mut verbs = Vec::with_capacity(items.len());
            for item in items {
                let verb = item
                    .as_str()
                    .ok_or_else(|| "input.allowed_verbs items must be strings".to_string())?;
                if !SUPPORTED_VERBS.contains(&verb) {
                    return Err(format!(
                        "input.allowed_verbs contains unsupported verb {verb:?}"
                    ));
                }
                if verbs.iter().any(|existing: &String| existing == verb) {
                    return Err(format!(
                        "input.allowed_verbs contains duplicate verb {verb:?}"
                    ));
                }
                verbs.push(verb.to_string());
            }
            verbs
        }
    };

    let limits_map = match root.get("limits") {
        None => return Err("input.limits is required".to_string()),
        Some(value) => as_object(value, "input.limits")?,
    };
    check_keys(
        limits_map,
        &[
            "per_call_budget",
            "wall_timeout_ms",
            "output_cap_bytes",
            "max_k_calls",
            "max_source_bytes",
            "max_frame_bytes",
        ],
        "input.limits",
    )?;
    let limits = Limits {
        per_call_budget: limit_value(limits_map, "per_call_budget", 1200, 1, 2000)?,
        wall_timeout_ms: limit_value(limits_map, "wall_timeout_ms", 10000, 50, 120000)?,
        output_cap_bytes: limit_value(limits_map, "output_cap_bytes", 16384, 1, 262144)?,
        max_k_calls: limit_value(limits_map, "max_k_calls", 32, 1, 256)?,
        max_source_bytes: limit_value(limits_map, "max_source_bytes", 65536, 1, 262144)?,
        max_frame_bytes: limit_value(limits_map, "max_frame_bytes", 1048576, 1024, 4194304)?,
    };

    let steps_value = root
        .get("steps")
        .ok_or_else(|| "input.steps is required".to_string())?;
    let step_items = steps_value
        .as_array()
        .ok_or_else(|| "input.steps must be an array".to_string())?;
    if step_items.is_empty() || step_items.len() > 16 {
        return Err("input.steps must contain 1..16 steps".to_string());
    }
    let mut steps = Vec::with_capacity(step_items.len());
    for (index, item) in step_items.iter().enumerate() {
        let label = format!("input.steps[{index}]");
        let map = as_object(item, &label)?;
        let kind = require_string(map, "kind", &label)?;
        match kind {
            "extract" => {
                check_keys(map, &["kind", "response_text"], &label)?;
                let response_text = require_string(map, "response_text", &label)?.to_string();
                steps.push(StepSpec::Extract { response_text });
            }
            "execute" => {
                check_keys(
                    map,
                    &[
                        "kind",
                        "source",
                        "response_text",
                        "budget",
                        "wall_timeout_ms",
                        "output_cap_bytes",
                        "max_k_calls",
                    ],
                    &label,
                )?;
                let source = opt_string(map, "source", &label)?;
                let response_text = opt_string(map, "response_text", &label)?;
                if source.is_some() == response_text.is_some() {
                    return Err(format!(
                        "{label} must have exactly one of 'source' or 'response_text'"
                    ));
                }
                let budget = step_override(map, "budget", 1, 2000)?;
                if let Some(value) = budget {
                    if value > limits.per_call_budget {
                        return Err(format!(
                            "{label}.budget {value} exceeds limits.per_call_budget {}",
                            limits.per_call_budget
                        ));
                    }
                }
                let wall_timeout_ms = step_override(map, "wall_timeout_ms", 50, 120000)?;
                if let Some(value) = wall_timeout_ms {
                    if value > limits.wall_timeout_ms {
                        return Err(format!(
                            "{label}.wall_timeout_ms {value} exceeds limits.wall_timeout_ms {}",
                            limits.wall_timeout_ms
                        ));
                    }
                }
                let output_cap_bytes = step_override(map, "output_cap_bytes", 1, 262144)?;
                if let Some(value) = output_cap_bytes {
                    if value > limits.output_cap_bytes {
                        return Err(format!(
                            "{label}.output_cap_bytes {value} exceeds limits.output_cap_bytes {}",
                            limits.output_cap_bytes
                        ));
                    }
                }
                let max_k_calls = step_override(map, "max_k_calls", 1, 256)?;
                if let Some(value) = max_k_calls {
                    if value > limits.max_k_calls {
                        return Err(format!(
                            "{label}.max_k_calls {value} exceeds limits.max_k_calls {}",
                            limits.max_k_calls
                        ));
                    }
                }
                steps.push(StepSpec::Execute {
                    source,
                    response_text,
                    budget,
                    wall_timeout_ms,
                    output_cap_bytes,
                    max_k_calls,
                });
            }
            other => {
                return Err(format!(
                    "{label}.kind {other:?} must be 'extract' or 'execute'"
                ))
            }
        }
    }

    Ok(Scenario {
        id,
        language,
        workspace,
        session,
        allowed_verbs,
        limits,
        steps,
    })
}

// ---------------------------------------------------------------------------
// Temp root and fixture setup
// ---------------------------------------------------------------------------

struct TempRoot {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn create_temp_root() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let seed = nanos ^ (pid << 32);
    for attempt in 0..1000u32 {
        let mut state = seed ^ ((attempt as u128) << 64) ^ 0x9e37_79b9_7f4a_7c15u128;
        let mut suffix = String::with_capacity(12);
        for _ in 0..12 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
            suffix.push(ALPHABET[(state % ALPHABET.len() as u128) as usize] as char);
        }
        let candidate = base.join(format!("gkh-codemode-{suffix}"));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                let canonical = fs::canonicalize(&candidate)
                    .map_err(|e| format!("canonicalize temp root: {e}"))?;
                return Ok(canonical);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create temp root {}: {e}", candidate.display())),
        }
    }
    Err("could not create unique temp root".to_string())
}

fn write_file(path: &Path, content: &str, mode: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    fs::write(path, content.as_bytes()).map_err(|e| format!("write {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn setup_fixture(
    scenario: &Scenario,
    temp_root: &Path,
    workspace: &Path,
    session_env: &HashMap<String, String>,
) -> Result<(), String> {
    let home = temp_root.join("home");
    let tmp_dir = temp_root.join("tmp");
    let bin_dir = temp_root.join("bin");
    let runner_home = temp_root.join("runner-home");
    let runner_tmp = temp_root.join("runner-tmp");
    for dir in [
        &home,
        &tmp_dir,
        &bin_dir,
        &runner_home,
        &runner_tmp,
        workspace,
    ] {
        fs::create_dir_all(dir).map_err(|e| format!("create dir {}: {e}", dir.display()))?;
    }
    for (rel, content) in &scenario.workspace.files {
        write_file(&workspace.join(rel), content, 0o644)?;
    }
    for (rel, content) in &scenario.workspace.executables {
        write_file(&workspace.join(rel), content, 0o755)?;
    }
    for rel in &scenario.workspace.dirs {
        fs::create_dir_all(workspace.join(rel))
            .map_err(|e| format!("create dir {}: {e}", workspace.join(rel).display()))?;
    }
    if let Some(git) = &scenario.workspace.git {
        if git.init {
            let mut git_env = session_env.clone();
            git_env.insert("GIT_AUTHOR_NAME".to_string(), "GKH Parity".to_string());
            git_env.insert(
                "GIT_AUTHOR_EMAIL".to_string(),
                "parity@example.invalid".to_string(),
            );
            git_env.insert("GIT_COMMITTER_NAME".to_string(), "GKH Parity".to_string());
            git_env.insert(
                "GIT_COMMITTER_EMAIL".to_string(),
                "parity@example.invalid".to_string(),
            );
            git_env.insert(
                "GIT_AUTHOR_DATE".to_string(),
                "2026-01-01T00:00:00+00:00".to_string(),
            );
            git_env.insert(
                "GIT_COMMITTER_DATE".to_string(),
                "2026-01-01T00:00:00+00:00".to_string(),
            );
            let init_args = vec!["init".to_string(), "-b".to_string(), git.branch.clone()];
            let init = run_captured("git", &init_args, &git_env, Some(workspace), None)?;
            if !init.status.success() {
                let fallback = run_captured(
                    "git",
                    &["init".to_string()],
                    &git_env,
                    Some(workspace),
                    None,
                )?;
                if !fallback.status.success() {
                    return Err(format!(
                        "git init failed: {}",
                        String::from_utf8_lossy(&fallback.stderr).trim()
                    ));
                }
                let checkout = run_captured(
                    "git",
                    &["checkout".to_string(), "-b".to_string(), git.branch.clone()],
                    &git_env,
                    Some(workspace),
                    None,
                )?;
                if !checkout.status.success() {
                    return Err(format!(
                        "git checkout -b failed: {}",
                        String::from_utf8_lossy(&checkout.stderr).trim()
                    ));
                }
            }
            if git.commit_all {
                let add = run_captured(
                    "git",
                    &["add".to_string(), "-A".to_string()],
                    &git_env,
                    Some(workspace),
                    None,
                )?;
                if !add.status.success() {
                    return Err(format!(
                        "git add -A failed: {}",
                        String::from_utf8_lossy(&add.stderr).trim()
                    ));
                }
                let commit = run_captured(
                    "git",
                    &[
                        "commit".to_string(),
                        "-m".to_string(),
                        git.commit_message.clone(),
                    ],
                    &git_env,
                    Some(workspace),
                    None,
                )?;
                if !commit.status.success() {
                    return Err(format!(
                        "git commit failed: {}",
                        String::from_utf8_lossy(&commit.stderr).trim()
                    ));
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Active execute step state and console capture
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ConsoleEvent {
    stream: String,
    text: String,
}

#[derive(Clone, Debug)]
struct HostErrorEntry {
    call_id: u64,
    verb: String,
    class: String,
    message: String,
}

#[derive(Clone, Debug)]
struct StepError {
    class: String,
    message: String,
    phase: String,
}

struct ActiveStep {
    execute_id: u64,
    per_call_budget: u64,
    max_k_calls: u64,
    output_cap_bytes: usize,
    deadline: Instant,
    console: Vec<ConsoleEvent>,
    stdout: String,
    stderr: String,
    output_bytes: usize,
    output_truncated: bool,
    responses: Vec<Value>,
    receipts: Vec<Value>,
    receipt_seen: HashSet<String>,
    host_errors: Vec<HostErrorEntry>,
    last_call_id: u64,
}

impl ActiveStep {
    fn new(
        execute_id: u64,
        per_call_budget: u64,
        max_k_calls: u64,
        output_cap_bytes: u64,
        deadline: Instant,
    ) -> Self {
        Self {
            execute_id,
            per_call_budget,
            max_k_calls,
            output_cap_bytes: output_cap_bytes as usize,
            deadline,
            console: Vec::new(),
            stdout: String::new(),
            stderr: String::new(),
            output_bytes: 0,
            output_truncated: false,
            responses: Vec::new(),
            receipts: Vec::new(),
            receipt_seen: HashSet::new(),
            host_errors: Vec::new(),
            last_call_id: 0,
        }
    }

    fn call_count(&self) -> u64 {
        (self.responses.len() + self.host_errors.len()) as u64
    }

    fn push_console(&mut self, stream: &str, text: &str) {
        if self.output_truncated {
            return;
        }
        let remaining = self.output_cap_bytes.saturating_sub(self.output_bytes);
        if text.len() > remaining {
            let prefix = crate::result::utf8_prefix_within(text, remaining);
            if !prefix.is_empty() {
                self.append_console(stream, prefix);
            }
            self.output_truncated = true;
        } else {
            self.append_console(stream, text);
        }
    }

    fn append_console(&mut self, stream: &str, text: &str) {
        self.console.push(ConsoleEvent {
            stream: stream.to_string(),
            text: text.to_string(),
        });
        self.output_bytes += text.len();
        match stream {
            "stderr" => self.stderr.push_str(text),
            _ => self.stdout.push_str(text),
        }
    }

    fn record_response(&mut self, response: &Response) {
        // responses[] stay exact Phase 2 responses (including unsealed
        // in-process read/write/patch/edit receipts). receipts[] are sealed
        // host audit copies: seal an unsealed receipt with prev_sha256="",
        // preserve an existing seal, then deduplicate by the sealed sha256 in
        // first-occurrence order.
        for receipt in &response.provenance.commands {
            let audit = sealed_receipt_copy(receipt);
            let sha = audit
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if self.receipt_seen.insert(sha) {
                self.receipts.push(audit);
            }
        }
        self.responses.push(response.to_value());
    }

    fn observation_tokens(&self) -> u64 {
        self.responses
            .iter()
            .map(|response| {
                response
                    .get("token_estimate")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            })
            .sum()
    }
}

// ---------------------------------------------------------------------------
// k.call argument validation / Kernel dispatch
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct HostReject {
    code: i64,
    class: String,
    message: String,
}

impl HostReject {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::INVALID_ARGUMENTS,
            class: "InvalidArguments".to_string(),
            message: message.into(),
        }
    }

    fn permission(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::PERMISSION_DENIED,
            class: "PermissionDenied".to_string(),
            message: message.into(),
        }
    }

    fn unknown_verb(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::UNKNOWN_VERB,
            class: "UnknownVerb".to_string(),
            message: message.into(),
        }
    }

    fn budget(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::BUDGET_EXCEEDED,
            class: "BudgetExceeded".to_string(),
            message: message.into(),
        }
    }

    fn max_calls(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::MAX_CALLS_EXCEEDED,
            class: "MaxCallsExceeded".to_string(),
            message: message.into(),
        }
    }

    fn kernel(message: impl Into<String>) -> Self {
        Self {
            code: protocol::codes::HOST_ERROR,
            class: "KernelError".to_string(),
            message: message.into(),
        }
    }
}

/// Build a sealed audit copy of a Phase 2 receipt for `step.receipts[]`.
/// Unsealed in-process receipts are sealed exactly once with `prev_sha256=""`;
/// already-sealed receipts keep their existing seal byte-for-byte.
fn sealed_receipt_copy(receipt: &CommandReceipt) -> Value {
    if receipt.sha256.is_empty() {
        receipt.seal("").to_value()
    } else {
        receipt.to_value()
    }
}

fn check_unknown_args(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), HostReject> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(HostReject::invalid(format!("unknown argument '{key}'")));
        }
    }
    Ok(())
}

fn required_string_arg(args: &Map<String, Value>, name: &str) -> Result<String, HostReject> {
    match args.get(name) {
        None => Err(HostReject::invalid(format!(
            "missing required argument '{name}'"
        ))),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(HostReject::invalid(format!(
            "argument '{name}' must be string"
        ))),
    }
}

fn optional_string_arg(
    args: &Map<String, Value>,
    name: &str,
    default: &str,
) -> Result<String, HostReject> {
    match args.get(name) {
        None => Ok(default.to_string()),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(HostReject::invalid(format!(
            "argument '{name}' must be string"
        ))),
    }
}

fn optional_bool_arg(
    args: &Map<String, Value>,
    name: &str,
    default: bool,
) -> Result<bool, HostReject> {
    match args.get(name) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(HostReject::invalid(format!(
            "argument '{name}' must be boolean"
        ))),
    }
}

fn optional_int_arg(args: &Map<String, Value>, name: &str) -> Result<Option<i64>, HostReject> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or_else(|| {
            HostReject::invalid(format!("argument '{name}' must be integer or null"))
        }),
    }
}

fn optional_int_default_arg(
    args: &Map<String, Value>,
    name: &str,
    default: i64,
    minimum: i64,
) -> Result<i64, HostReject> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => {
            let n = value
                .as_i64()
                .ok_or_else(|| HostReject::invalid(format!("argument '{name}' must be integer")))?;
            if n < minimum {
                return Err(HostReject::invalid(format!(
                    "argument '{name}' must be an integer >= {minimum}"
                )));
            }
            Ok(n)
        }
    }
}

fn resolve_budget(
    args: &Map<String, Value>,
    default: u64,
    per_call_budget: u64,
) -> Result<i64, HostReject> {
    match args.get("budget") {
        None => Ok(default.min(per_call_budget) as i64),
        Some(value) => {
            let n = value.as_i64().ok_or_else(|| {
                HostReject::invalid("argument 'budget' must be a positive integer")
            })?;
            if n <= 0 {
                return Err(HostReject::invalid(
                    "argument 'budget' must be a positive integer",
                ));
            }
            if n as u64 > per_call_budget {
                return Err(HostReject::budget(format!(
                    "budget {n} exceeds per_call_budget {per_call_budget}"
                )));
            }
            Ok(n)
        }
    }
}

enum ValidatedCall {
    Read {
        path: String,
        start: Option<i64>,
        end: Option<i64>,
        start_line: Option<i64>,
        end_line: Option<i64>,
        budget: i64,
    },
    Write {
        path: String,
        content: String,
        overwrite: bool,
        budget: i64,
    },
    Patch {
        path: String,
        target: String,
        replacement: String,
        budget: i64,
    },
    Edit {
        path: String,
        search: String,
        replace: String,
        target: String,
        replacement: String,
        budget: i64,
    },
    Exec {
        cmd: Value,
        timeout: i64,
        budget: i64,
    },
    Search {
        pattern: String,
        path: String,
        include_tests: bool,
        context_lines: i64,
        budget: i64,
    },
    Status {
        budget: i64,
    },
    AuditDeliverables {
        path: String,
        claims: Option<Value>,
        scan_scope: String,
        budget: i64,
    },
}

fn validate_call(
    verb: &str,
    args: &Map<String, Value>,
    per_call_budget: u64,
    deadline: Instant,
) -> Result<ValidatedCall, HostReject> {
    match verb {
        "read" => {
            check_unknown_args(
                args,
                &["path", "start", "end", "start_line", "end_line", "budget"],
            )?;
            let path = required_string_arg(args, "path")?;
            let start = optional_int_arg(args, "start")?;
            let end = optional_int_arg(args, "end")?;
            let start_line = optional_int_arg(args, "start_line")?;
            let end_line = optional_int_arg(args, "end_line")?;
            let budget = resolve_budget(args, 1200, per_call_budget)?;
            Ok(ValidatedCall::Read {
                path,
                start,
                end,
                start_line,
                end_line,
                budget,
            })
        }
        "write" => {
            check_unknown_args(args, &["path", "content", "overwrite", "budget"])?;
            let path = required_string_arg(args, "path")?;
            let content = required_string_arg(args, "content")?;
            let overwrite = optional_bool_arg(args, "overwrite", true)?;
            let budget = resolve_budget(args, 400, per_call_budget)?;
            Ok(ValidatedCall::Write {
                path,
                content,
                overwrite,
                budget,
            })
        }
        "patch" => {
            check_unknown_args(args, &["path", "target", "replacement", "budget"])?;
            let path = required_string_arg(args, "path")?;
            let target = required_string_arg(args, "target")?;
            let replacement = required_string_arg(args, "replacement")?;
            let budget = resolve_budget(args, 400, per_call_budget)?;
            Ok(ValidatedCall::Patch {
                path,
                target,
                replacement,
                budget,
            })
        }
        "edit" => {
            check_unknown_args(
                args,
                &[
                    "path",
                    "search",
                    "replace",
                    "target",
                    "replacement",
                    "budget",
                ],
            )?;
            let path = required_string_arg(args, "path")?;
            let search = optional_string_arg(args, "search", "")?;
            let replace = optional_string_arg(args, "replace", "")?;
            let target = optional_string_arg(args, "target", "")?;
            let replacement = optional_string_arg(args, "replacement", "")?;
            let budget = resolve_budget(args, 400, per_call_budget)?;
            Ok(ValidatedCall::Edit {
                path,
                search,
                replace,
                target,
                replacement,
                budget,
            })
        }
        "exec" => {
            check_unknown_args(args, &["cmd", "timeout", "budget"])?;
            let cmd = match args.get("cmd") {
                Some(Value::String(value)) => Value::String(value.clone()),
                Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
                    Value::Array(items.clone())
                }
                _ => {
                    return Err(HostReject::invalid(
                        "argument 'cmd' must be string or array of strings",
                    ))
                }
            };
            let requested_timeout = match args.get("timeout") {
                None => 30i64,
                Some(value) => {
                    let n = value.as_i64().ok_or_else(|| {
                        HostReject::invalid(
                            "argument 'timeout' must be an integer between 1 and 600",
                        )
                    })?;
                    if !(1..=600).contains(&n) {
                        return Err(HostReject::invalid(
                            "argument 'timeout' must be an integer between 1 and 600",
                        ));
                    }
                    n
                }
            };
            let budget = resolve_budget(args, 400, per_call_budget)?;
            let remaining_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            let wall_cap_secs = ((remaining_ms.saturating_add(999)) / 1000).max(1) as i64;
            let timeout = requested_timeout.min(wall_cap_secs).max(1);
            Ok(ValidatedCall::Exec {
                cmd,
                timeout,
                budget,
            })
        }
        "search" => {
            check_unknown_args(
                args,
                &[
                    "pattern",
                    "path",
                    "include_tests",
                    "context_lines",
                    "budget",
                ],
            )?;
            let pattern = required_string_arg(args, "pattern")?;
            let path = optional_string_arg(args, "path", ".")?;
            let include_tests = optional_bool_arg(args, "include_tests", false)?;
            let context_lines = optional_int_default_arg(args, "context_lines", 0, 0)?;
            let budget = resolve_budget(args, 1000, per_call_budget)?;
            Ok(ValidatedCall::Search {
                pattern,
                path,
                include_tests,
                context_lines,
                budget,
            })
        }
        "status" => {
            check_unknown_args(args, &["budget"])?;
            // Code-mode status default is 1200 (not Phase 2's 400 call-site
            // default) so the exact Phase 2 status(1200) payload keeps all 65
            // verbs and the plugin listing (D-P3-02).
            let budget = resolve_budget(args, 1200, per_call_budget)?;
            Ok(ValidatedCall::Status { budget })
        }
        "audit_deliverables" => {
            check_unknown_args(args, &["path", "claims", "scan_scope", "budget"])?;
            let path = required_string_arg(args, "path")?;
            let claims = match args.get("claims") {
                None | Some(Value::Null) => None,
                Some(value @ Value::Array(_)) => Some(value.clone()),
                Some(_) => {
                    return Err(HostReject::invalid(
                        "argument 'claims' must be array or null",
                    ))
                }
            };
            let scan_scope = optional_string_arg(args, "scan_scope", "diff")?;
            let budget = resolve_budget(args, 1200, per_call_budget)?;
            Ok(ValidatedCall::AuditDeliverables {
                path,
                claims,
                scan_scope,
                budget,
            })
        }
        _ => Err(HostReject::unknown_verb(format!("unknown verb '{verb}'"))),
    }
}

fn dispatch_kernel(kernel: &mut Kernel, call: ValidatedCall) -> Result<Response, KernelError> {
    match call {
        ValidatedCall::Read {
            path,
            start,
            end,
            start_line,
            end_line,
            budget,
        } => kernel.read(&path, start, end, start_line, end_line, budget),
        ValidatedCall::Write {
            path,
            content,
            overwrite,
            budget,
        } => Ok(kernel.write(&path, &content, overwrite, budget)),
        ValidatedCall::Patch {
            path,
            target,
            replacement,
            budget,
        } => Ok(kernel.patch(&path, &target, &replacement, budget)),
        ValidatedCall::Edit {
            path,
            search,
            replace,
            target,
            replacement,
            budget,
        } => Ok(kernel.edit(&path, &search, &replace, &target, &replacement, budget)),
        ValidatedCall::Exec {
            cmd,
            timeout,
            budget,
        } => kernel.exec(&cmd, timeout, budget),
        ValidatedCall::Search {
            pattern,
            path,
            include_tests,
            context_lines,
            budget,
        } => kernel.search(&pattern, &path, include_tests, context_lines, budget),
        ValidatedCall::Status { budget } => Ok(kernel.status(budget)),
        ValidatedCall::AuditDeliverables {
            path,
            claims,
            scan_scope,
            budget,
        } => kernel.audit_deliverables(&path, claims.as_ref(), budget, &scan_scope),
    }
}

// ---------------------------------------------------------------------------
// Frame classification / protocol handling
// ---------------------------------------------------------------------------

enum FrameKind<'a> {
    Request {
        id: u64,
        method: &'a str,
        params: &'a Value,
    },
    Response {
        id: u64,
        result: Option<&'a Value>,
        error: Option<&'a Value>,
    },
    Notification {
        method: &'a str,
        params: &'a Value,
    },
}

fn id_value(value: &Value) -> Result<u64, String> {
    value
        .as_u64()
        .filter(|id| *id >= 1)
        .ok_or_else(|| "JSON-RPC id must be an integer >= 1".to_string())
}

fn classify_frame(frame: &Value) -> Result<FrameKind<'_>, String> {
    let map = frame
        .as_object()
        .ok_or_else(|| "protocol frame is not an object".to_string())?;
    match map.get("jsonrpc").and_then(Value::as_str) {
        Some("2.0") => {}
        Some(_) => return Err("unsupported jsonrpc version".to_string()),
        None => return Err("protocol frame missing jsonrpc".to_string()),
    }
    let has_id = map.contains_key("id");
    let has_method = map.contains_key("method");
    let has_result = map.contains_key("result");
    let has_error = map.contains_key("error");
    if has_id {
        let id = id_value(map.get("id").unwrap_or(&Value::Null))?;
        if has_method {
            if has_result || has_error {
                return Err("request frame mixes method with result/error".to_string());
            }
            check_keys(
                map,
                &["jsonrpc", "id", "method", "params"],
                "protocol request",
            )?;
            let method = map
                .get("method")
                .and_then(Value::as_str)
                .ok_or_else(|| "request method must be a string".to_string())?;
            let params = map
                .get("params")
                .ok_or_else(|| "request params are required".to_string())?;
            Ok(FrameKind::Request { id, method, params })
        } else if has_result ^ has_error {
            check_keys(
                map,
                &["jsonrpc", "id", "result", "error"],
                "protocol response",
            )?;
            Ok(FrameKind::Response {
                id,
                result: map.get("result"),
                error: map.get("error"),
            })
        } else {
            Err("response frame must have exactly one of result/error".to_string())
        }
    } else {
        if has_result || has_error || !has_method {
            return Err("notification frame shape is invalid".to_string());
        }
        check_keys(
            map,
            &["jsonrpc", "method", "params"],
            "protocol notification",
        )?;
        let method = map
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| "notification method must be a string".to_string())?;
        let params = map
            .get("params")
            .ok_or_else(|| "notification params are required".to_string())?;
        Ok(FrameKind::Notification { method, params })
    }
}

struct InitializeInfo {
    version: String,
    permission_model: bool,
}

fn validate_initialize_result(
    result: &Value,
    language: Language,
) -> Result<InitializeInfo, String> {
    let map = as_object(result, "initialize result")?;
    check_keys(
        map,
        &[
            "protocol_version",
            "language",
            "runtime_version",
            "permission_model",
            "capabilities",
        ],
        "initialize result",
    )?;
    match map.get("protocol_version").and_then(Value::as_str) {
        Some(PROTOCOL_VERSION) => {}
        _ => return Err("initialize result protocol_version mismatch".to_string()),
    }
    let reported_language = map
        .get("language")
        .and_then(Value::as_str)
        .ok_or_else(|| "initialize result language must be a string".to_string())?;
    if reported_language != language.as_str() {
        return Err(format!(
            "initialize result language {reported_language:?} does not match scenario language {}",
            language.as_str()
        ));
    }
    let version = map
        .get("runtime_version")
        .and_then(Value::as_str)
        .ok_or_else(|| "initialize result runtime_version must be a string".to_string())?
        .to_string();
    let permission_model = match map.get("permission_model") {
        Some(Value::Bool(value)) => *value,
        _ => return Err("initialize result permission_model must be a boolean".to_string()),
    };
    let capabilities = map
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| "initialize result capabilities must be an array".to_string())?;
    let mut has_call = false;
    let mut has_console = false;
    for capability in capabilities {
        match capability.as_str() {
            Some("k.call") => has_call = true,
            Some("k.console") => has_console = true,
            _ => return Err("initialize result capabilities contain an unknown value".to_string()),
        }
    }
    if !has_call || !has_console {
        return Err("initialize result capabilities must include k.call and k.console".to_string());
    }
    Ok(InitializeInfo {
        version,
        permission_model,
    })
}

struct KCallParams {
    execute_id: u64,
    call_id: u64,
    verb: String,
    args: Map<String, Value>,
}

fn parse_k_call_params(params: &Value) -> Result<KCallParams, String> {
    let map = as_object(params, "k.call params")?;
    check_keys(
        map,
        &["execute_id", "call_id", "verb", "args"],
        "k.call params",
    )?;
    let execute_id = map
        .get("execute_id")
        .and_then(Value::as_u64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| "k.call execute_id must be an integer >= 1".to_string())?;
    let call_id = map
        .get("call_id")
        .and_then(Value::as_u64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| "k.call call_id must be an integer >= 1".to_string())?;
    let verb = map
        .get("verb")
        .and_then(Value::as_str)
        .ok_or_else(|| "k.call verb must be a string".to_string())?
        .to_string();
    let args_value = map
        .get("args")
        .ok_or_else(|| "k.call args are required".to_string())?;
    let args = args_value
        .as_object()
        .ok_or_else(|| "k.call args must be an object".to_string())?
        .clone();
    Ok(KCallParams {
        execute_id,
        call_id,
        verb,
        args,
    })
}

fn parse_console_params(params: &Value) -> Result<(u64, String, String), String> {
    let map = as_object(params, "k.console params")?;
    check_keys(map, &["execute_id", "stream", "text"], "k.console params")?;
    let execute_id = map
        .get("execute_id")
        .and_then(Value::as_u64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| "k.console execute_id must be an integer >= 1".to_string())?;
    let stream = match map.get("stream").and_then(Value::as_str) {
        Some("stdout") => "stdout",
        Some("stderr") => "stderr",
        _ => return Err("k.console stream must be 'stdout' or 'stderr'".to_string()),
    };
    let text = map
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "k.console text must be a string".to_string())?
        .to_string();
    Ok((execute_id, stream.to_string(), text))
}

// ---------------------------------------------------------------------------
// Execute-step helpers
// ---------------------------------------------------------------------------

fn truncated_message(message: &str) -> String {
    truncate_utf8(message, ERROR_MESSAGE_MAX_BYTES).to_string()
}

fn phase_for_runner_error(class: &str) -> &'static str {
    match class {
        "ForbiddenConstruct" | "SyntaxError" => "validate",
        _ => "execute",
    }
}

fn error_value(error: &StepError) -> Value {
    json!({
        "class": error.class,
        "message": error.message,
        "phase": error.phase,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_result_value(
    status: &str,
    error: Option<&StepError>,
    extraction: Option<Value>,
    source_executed: Option<&str>,
    timed_out: bool,
    killed: bool,
    duration_ms: u64,
    active: &ActiveStep,
) -> Value {
    let console: Vec<Value> = active
        .console
        .iter()
        .map(|event| {
            json!({
                "stream": event.stream,
                "text": event.text,
            })
        })
        .collect();
    let host_errors: Vec<Value> = active
        .host_errors
        .iter()
        .map(|entry| {
            json!({
                "call_id": entry.call_id,
                "verb": entry.verb,
                "class": entry.class,
                "message": entry.message,
            })
        })
        .collect();
    json!({
        "kind": "execute",
        "status": status,
        "error": error.map(error_value),
        "extraction": extraction,
        "source_executed": source_executed,
        "timed_out": timed_out,
        "killed": killed,
        "duration_ms": duration_ms,
        "console": console,
        "stdout": active.stdout,
        "stderr": active.stderr,
        "output_bytes": active.output_bytes,
        "output_truncated": active.output_truncated,
        "call_count": active.call_count(),
        "responses": active.responses,
        "receipts": active.receipts,
        "host_errors": host_errors,
        "observation_token_estimate": active.observation_tokens(),
    })
}

fn empty_active_step(
    execute_id: u64,
    per_call_budget: u64,
    max_k_calls: u64,
    output_cap_bytes: u64,
) -> ActiveStep {
    ActiveStep::new(
        execute_id,
        per_call_budget,
        max_k_calls,
        output_cap_bytes,
        Instant::now(),
    )
}

fn terminated_step_result(
    execute_id: u64,
    per_call_budget: u64,
    max_k_calls: u64,
    output_cap_bytes: u64,
    duration_ms: u64,
) -> Value {
    let active = empty_active_step(execute_id, per_call_budget, max_k_calls, output_cap_bytes);
    let error = StepError {
        class: "RuntimeTerminated".to_string(),
        message: "runtime terminated after an earlier timeout/crash/protocol error; no respawn"
            .to_string(),
        phase: "execute".to_string(),
    };
    execute_result_value(
        "error",
        Some(&error),
        None,
        None,
        false,
        false,
        duration_ms,
        &active,
    )
}

// ---------------------------------------------------------------------------
// Scenario execution
// ---------------------------------------------------------------------------

fn build_runner_spec(
    language: Language,
    executable: &str,
    runtimes_dir: &Path,
    temp_root: &Path,
    limits: Limits,
) -> Result<(RuntimeSpec, Vec<String>, &'static str), HarnessError> {
    let runner_home = temp_root.join("runner-home");
    let runner_tmp = temp_root.join("runner-tmp");
    let env = clean_runner_env(&runner_home, &runner_tmp);
    let (args, kind) = match language {
        Language::JavaScript => {
            let script = runtimes_dir.join("js_runner.js");
            if !script.is_file() {
                return err(format!("JS runner missing: {}", script.display()));
            }
            let args = vec![
                "--permission".to_string(),
                format!("--allow-fs-read={}", runtimes_dir.to_string_lossy()),
                script.to_string_lossy().into_owned(),
            ];
            (args, "node")
        }
        Language::Python => {
            let script = runtimes_dir.join("python_runner.py");
            if !script.is_file() {
                return err(format!("Python runner missing: {}", script.display()));
            }
            let args = vec![
                "-I".to_string(),
                "-B".to_string(),
                script.to_string_lossy().into_owned(),
            ];
            (args, "python")
        }
    };
    let flags = args.clone();
    Ok((
        RuntimeSpec {
            executable: executable.to_string(),
            args,
            env,
            cwd: runner_home,
            max_frame_bytes: limits.max_frame_bytes as usize,
        },
        flags,
        kind,
    ))
}

fn initialize_runner(
    runtime: &mut Runtime,
    language: Language,
    limits: Limits,
) -> Result<InitializeInfo, HarnessError> {
    let params = json!({
        "protocol_version": PROTOCOL_VERSION,
        "language": language.as_str(),
        "limits": {
            "wall_timeout_ms": limits.wall_timeout_ms,
            "max_source_bytes": limits.max_source_bytes,
            "max_frame_bytes": limits.max_frame_bytes,
            "output_cap_bytes": limits.output_cap_bytes,
        },
    });
    let init_id = runtime
        .send_request("initialize", params)
        .map_err(HarnessError::new)?;
    let deadline = Instant::now() + Duration::from_millis(INITIALIZE_TIMEOUT_MS);
    match runtime.recv_until(deadline) {
        RecvOutcome::Event(RunnerEvent::Line(bytes)) => {
            let frame = protocol::parse_frame(&bytes).map_err(|detail| {
                HarnessError::new(format!("initialize protocol error: {detail}"))
            })?;
            match classify_frame(&frame) {
                Ok(FrameKind::Response { id, result, error }) if id == init_id => {
                    if let Some(error) = error {
                        return err(format!(
                            "runner initialize failed: {}",
                            serde_json::to_string(error).unwrap_or_default()
                        ));
                    }
                    let result = result
                        .ok_or_else(|| HarnessError::new("initialize response missing result"))?;
                    let info =
                        validate_initialize_result(result, language).map_err(HarnessError::new)?;
                    if language == Language::JavaScript && !info.permission_model {
                        return err(
                            "JS runner reported permission_model=false; refusing to run (harness error)",
                        );
                    }
                    if language == Language::Python && info.permission_model {
                        return err("Python runner reported permission_model=true; expected false");
                    }
                    Ok(info)
                }
                Ok(_) => err("runner sent an unexpected frame before initialize response"),
                Err(detail) => err(format!("initialize protocol error: {detail}")),
            }
        }
        RecvOutcome::Event(RunnerEvent::TooLarge) => {
            err("initialize frame exceeded max_frame_bytes")
        }
        RecvOutcome::Event(RunnerEvent::Eof) => {
            let tail = runtime.stderr_tail();
            err(format!(
                "runner exited during initialize{}",
                if tail.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", tail.trim())
                }
            ))
        }
        RecvOutcome::Event(RunnerEvent::IoError(detail)) => err(format!(
            "runner stdout read error during initialize: {detail}"
        )),
        RecvOutcome::Timeout | RecvOutcome::Disconnected => err("runner initialize timed out"),
    }
}

fn shutdown_runner(runtime: &mut Runtime) {
    let Ok(shutdown_id) = runtime.send_request("shutdown", json!({})) else {
        runtime.kill_and_reap();
        return;
    };
    let deadline = Instant::now() + Duration::from_millis(SHUTDOWN_TIMEOUT_MS);
    loop {
        if runtime.poll_exit() {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match runtime.recv_until(deadline) {
            RecvOutcome::Event(RunnerEvent::Line(bytes)) => match protocol::parse_frame(&bytes) {
                Ok(frame) => match classify_frame(&frame) {
                    Ok(FrameKind::Response { id, .. }) if id == shutdown_id => continue,
                    Ok(FrameKind::Notification { .. }) => continue,
                    _ => {
                        runtime.kill_and_reap();
                        return;
                    }
                },
                Err(_) => {
                    runtime.kill_and_reap();
                    return;
                }
            },
            RecvOutcome::Event(RunnerEvent::Eof) => break,
            RecvOutcome::Event(RunnerEvent::TooLarge)
            | RecvOutcome::Event(RunnerEvent::IoError(_)) => {
                runtime.kill_and_reap();
                return;
            }
            RecvOutcome::Timeout | RecvOutcome::Disconnected => break,
        }
    }
    if runtime.poll_exit() {
        runtime.join_threads();
    } else {
        runtime.kill_and_reap();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_k_call(
    kernel: &mut Kernel,
    active: &mut ActiveStep,
    allowed_verbs: &[String],
    frame_id: u64,
    params: &Value,
) -> Result<Value, String> {
    let call = parse_k_call_params(params)?;
    if call.execute_id != active.execute_id {
        return Err(format!(
            "k.call execute_id {} does not match active execute {}",
            call.execute_id, active.execute_id
        ));
    }
    if call.call_id <= active.last_call_id {
        return Err(format!(
            "k.call call_id {} is not monotonic (last {})",
            call.call_id, active.last_call_id
        ));
    }
    active.last_call_id = call.call_id;

    let attempt = active.call_count() + 1;
    let reject = if attempt > active.max_k_calls {
        Some(HostReject::max_calls(format!(
            "max_k_calls {} exceeded",
            active.max_k_calls
        )))
    } else if !SUPPORTED_VERBS.contains(&call.verb.as_str()) {
        Some(HostReject::unknown_verb(format!(
            "unknown verb '{}'",
            call.verb
        )))
    } else if !allowed_verbs.iter().any(|verb| verb == &call.verb) {
        Some(HostReject::permission(format!(
            "verb '{}' is not in allowed_verbs",
            call.verb
        )))
    } else {
        None
    };

    if let Some(reject) = reject {
        active.host_errors.push(HostErrorEntry {
            call_id: call.call_id,
            verb: call.verb.clone(),
            class: reject.class.clone(),
            message: reject.message.clone(),
        });
        return Ok(protocol::error_response(
            frame_id,
            reject.code,
            &reject.class,
            &reject.message,
        ));
    }

    let validated = match validate_call(
        &call.verb,
        &call.args,
        active.per_call_budget,
        active.deadline,
    ) {
        Ok(call) => call,
        Err(reject) => {
            active.host_errors.push(HostErrorEntry {
                call_id: call.call_id,
                verb: call.verb.clone(),
                class: reject.class.clone(),
                message: reject.message.clone(),
            });
            return Ok(protocol::error_response(
                frame_id,
                reject.code,
                &reject.class,
                &reject.message,
            ));
        }
    };

    match dispatch_kernel(kernel, validated) {
        Ok(response) => {
            let response_value = response.to_value();
            active.record_response(&response);
            Ok(protocol::response(
                frame_id,
                json!({"response": response_value}),
            ))
        }
        Err(kernel_error) => {
            let reject = HostReject::kernel(kernel_error.message().to_string());
            active.host_errors.push(HostErrorEntry {
                call_id: call.call_id,
                verb: call.verb.clone(),
                class: reject.class.clone(),
                message: reject.message.clone(),
            });
            Ok(protocol::error_response(
                frame_id,
                reject.code,
                &reject.class,
                &reject.message,
            ))
        }
    }
}

fn validate_execute_result(result: &Value) -> Result<(String, Option<StepError>), String> {
    let map = as_object(result, "execute result")?;
    check_keys(map, &["status", "error"], "execute result")?;
    let status = match map.get("status").and_then(Value::as_str) {
        Some("ok") => "ok",
        Some("error") => "error",
        _ => return Err("execute result status must be 'ok' or 'error'".to_string()),
    };
    let error = match map.get("error") {
        Some(Value::Null) | None => None,
        Some(value) => {
            let error_map = as_object(value, "execute result error")?;
            check_keys(error_map, &["class", "message"], "execute result error")?;
            let class = error_map
                .get("class")
                .and_then(Value::as_str)
                .ok_or_else(|| "execute result error.class must be a string".to_string())?
                .to_string();
            let message = error_map
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| "execute result error.message must be a string".to_string())?
                .to_string();
            Some(StepError {
                class,
                message,
                phase: String::new(),
            })
        }
    };
    if status == "error" && error.is_none() {
        return Err("execute result status=error requires an error object".to_string());
    }
    let error = error.map(|mut error| {
        let class = if error.class.is_empty() {
            "Error".to_string()
        } else {
            error.class
        };
        error.phase = phase_for_runner_error(&class).to_string();
        error.class = class;
        error.message = truncated_message(&error.message);
        error
    });
    Ok((status.to_string(), error))
}

#[allow(clippy::too_many_arguments)]
fn run_execute_loop(
    runtime: &mut Runtime,
    kernel: &mut Kernel,
    active: &mut ActiveStep,
    allowed_verbs: &[String],
    execute_host_id: u64,
) -> ExecuteLoopEnd {
    loop {
        if Instant::now() >= active.deadline {
            return ExecuteLoopEnd::Timeout;
        }
        match runtime.recv_until(active.deadline) {
            RecvOutcome::Timeout => return ExecuteLoopEnd::Timeout,
            RecvOutcome::Disconnected => {
                return ExecuteLoopEnd::Crashed(
                    "runner stdout channel closed before an execute response".to_string(),
                )
            }
            RecvOutcome::Event(RunnerEvent::TooLarge) => {
                return ExecuteLoopEnd::Protocol("runner frame exceeds max_frame_bytes".to_string())
            }
            RecvOutcome::Event(RunnerEvent::IoError(detail)) => {
                return ExecuteLoopEnd::Crashed(format!("runner stdout read error: {detail}"))
            }
            RecvOutcome::Event(RunnerEvent::Eof) => {
                return ExecuteLoopEnd::Crashed(
                    "runner exited before an execute response".to_string(),
                )
            }
            RecvOutcome::Event(RunnerEvent::Line(bytes)) => {
                let frame = match protocol::parse_frame(&bytes) {
                    Ok(frame) => frame,
                    Err(detail) => return ExecuteLoopEnd::Protocol(detail),
                };
                match classify_frame(&frame) {
                    Ok(FrameKind::Response { id, result, error }) => {
                        if id != execute_host_id {
                            return ExecuteLoopEnd::Protocol(format!(
                                "runner response id {id} does not match execute request id {execute_host_id}"
                            ));
                        }
                        if error.is_some() {
                            return ExecuteLoopEnd::Protocol(
                                "runner returned a JSON-RPC error response for execute".to_string(),
                            );
                        }
                        let Some(result) = result else {
                            return ExecuteLoopEnd::Protocol(
                                "execute response missing result".to_string(),
                            );
                        };
                        return match validate_execute_result(result) {
                            Ok((status, error)) => ExecuteLoopEnd::Completed { status, error },
                            Err(detail) => ExecuteLoopEnd::Protocol(detail),
                        };
                    }
                    Ok(FrameKind::Notification { method, params }) => {
                        if method != "k.console" {
                            return ExecuteLoopEnd::Protocol(format!(
                                "unexpected runner notification method {method:?}"
                            ));
                        }
                        let (execute_id, stream, text) = match parse_console_params(params) {
                            Ok(parsed) => parsed,
                            Err(detail) => return ExecuteLoopEnd::Protocol(detail),
                        };
                        if execute_id != active.execute_id {
                            return ExecuteLoopEnd::Protocol(format!(
                                "k.console execute_id {execute_id} does not match active execute {}",
                                active.execute_id
                            ));
                        }
                        active.push_console(&stream, &text);
                    }
                    Ok(FrameKind::Request { id, method, params }) => {
                        if method != "k.call" {
                            return ExecuteLoopEnd::Protocol(format!(
                                "unexpected runner request method {method:?}"
                            ));
                        }
                        let response =
                            match handle_k_call(kernel, active, allowed_verbs, id, params) {
                                Ok(response) => response,
                                Err(detail) => return ExecuteLoopEnd::Protocol(detail),
                            };
                        if let Err(detail) = runtime.send_value(&response) {
                            return ExecuteLoopEnd::Crashed(detail);
                        }
                    }
                    Err(detail) => return ExecuteLoopEnd::Protocol(detail),
                }
            }
        }
    }
}

enum ExecuteLoopEnd {
    Completed {
        status: String,
        error: Option<StepError>,
    },
    Timeout,
    Protocol(String),
    Crashed(String),
}

fn execute_step(
    runtime: &mut Runtime,
    kernel: &mut Kernel,
    scenario: &Scenario,
    step_index: usize,
    step: &StepSpec,
    tools: &CompileTools,
    runner_terminated: &mut bool,
) -> Result<(Value, bool), HarnessError> {
    let step_start = Instant::now();
    let StepSpec::Execute {
        source,
        response_text,
        budget,
        wall_timeout_ms,
        output_cap_bytes,
        max_k_calls,
    } = step
    else {
        unreachable!("execute_step called for non-execute step");
    };
    let per_call_budget = budget.unwrap_or(scenario.limits.per_call_budget);
    let wall_ms = wall_timeout_ms.unwrap_or(scenario.limits.wall_timeout_ms);
    let cap = output_cap_bytes.unwrap_or(scenario.limits.output_cap_bytes);
    let max_calls = max_k_calls.unwrap_or(scenario.limits.max_k_calls);
    let execute_id = step_index as u64 + 1;

    if *runner_terminated {
        let duration = step_start.elapsed().as_millis() as u64;
        let value = terminated_step_result(execute_id, per_call_budget, max_calls, cap, duration);
        return Ok((value, false));
    }

    let mut extraction_value = None;
    let source_text = if let Some(source) = source {
        source.clone()
    } else {
        let response_text = response_text.as_deref().unwrap_or("");
        let outcome = extract(scenario.language, response_text, tools);
        let extraction = extraction_object(&outcome);
        extraction_value = Some(extraction);
        match outcome {
            ExtractOutcome {
                code: Some(code), ..
            } => code,
            ExtractOutcome {
                error: Some(error), ..
            } => {
                let step_error = StepError {
                    class: error.class,
                    message: truncated_message(&error.message),
                    phase: "extract".to_string(),
                };
                let active = empty_active_step(execute_id, per_call_budget, max_calls, cap);
                let duration = step_start.elapsed().as_millis() as u64;
                return Ok((
                    execute_result_value(
                        "error",
                        Some(&step_error),
                        extraction_value,
                        None,
                        false,
                        false,
                        duration,
                        &active,
                    ),
                    false,
                ));
            }
            _ => {
                let step_error = StepError {
                    class: "ExtractionError".to_string(),
                    message: "no code found in response_text".to_string(),
                    phase: "extract".to_string(),
                };
                let active = empty_active_step(execute_id, per_call_budget, max_calls, cap);
                let duration = step_start.elapsed().as_millis() as u64;
                return Ok((
                    execute_result_value(
                        "error",
                        Some(&step_error),
                        extraction_value,
                        None,
                        false,
                        false,
                        duration,
                        &active,
                    ),
                    false,
                ));
            }
        }
    };

    if source_text.len() > scenario.limits.max_source_bytes as usize {
        let step_error = StepError {
            class: "SourceTooLarge".to_string(),
            message: format!(
                "source is {} UTF-8 bytes; max_source_bytes is {}",
                source_text.len(),
                scenario.limits.max_source_bytes
            ),
            phase: "validate".to_string(),
        };
        let active = empty_active_step(execute_id, per_call_budget, max_calls, cap);
        let duration = step_start.elapsed().as_millis() as u64;
        return Ok((
            execute_result_value(
                "error",
                Some(&step_error),
                extraction_value,
                None,
                false,
                false,
                duration,
                &active,
            ),
            false,
        ));
    }

    let deadline = Instant::now() + Duration::from_millis(wall_ms);
    let mut active = ActiveStep::new(execute_id, per_call_budget, max_calls, cap, deadline);
    let execute_params = json!({
        "execute_id": execute_id,
        "source": source_text,
        "wall_timeout_ms": wall_ms,
        "max_k_calls": max_calls,
    });
    let execute_host_id = match runtime.send_request("execute", execute_params) {
        Ok(id) => id,
        Err(detail) => {
            *runner_terminated = true;
            runtime.kill_and_reap();
            let step_error = StepError {
                class: "RuntimeCrashed".to_string(),
                message: format!("failed to send execute request: {detail}"),
                phase: "execute".to_string(),
            };
            let duration = step_start.elapsed().as_millis() as u64;
            return Ok((
                execute_result_value(
                    "error",
                    Some(&step_error),
                    extraction_value,
                    None,
                    false,
                    false,
                    duration,
                    &active,
                ),
                true,
            ));
        }
    };
    let source_executed = Some(source_text.clone());

    let end = run_execute_loop(
        runtime,
        kernel,
        &mut active,
        &scenario.allowed_verbs,
        execute_host_id,
    );
    let duration = step_start.elapsed().as_millis() as u64;
    let (value, terminate) = match end {
        ExecuteLoopEnd::Completed { status, error } => {
            let value = execute_result_value(
                &status,
                error.as_ref(),
                extraction_value,
                source_executed.as_deref(),
                false,
                false,
                duration,
                &active,
            );
            (value, false)
        }
        ExecuteLoopEnd::Timeout => {
            runtime.kill_and_reap();
            let step_error = StepError {
                class: "TimeoutError".to_string(),
                message: format!("execute wall timeout after {wall_ms}ms"),
                phase: "execute".to_string(),
            };
            let value = execute_result_value(
                "timeout",
                Some(&step_error),
                extraction_value,
                source_executed.as_deref(),
                true,
                true,
                duration,
                &active,
            );
            (value, true)
        }
        ExecuteLoopEnd::Protocol(detail) => {
            runtime.kill_and_reap();
            let step_error = StepError {
                class: "ProtocolError".to_string(),
                message: truncated_message(&detail),
                phase: "execute".to_string(),
            };
            let value = execute_result_value(
                "error",
                Some(&step_error),
                extraction_value,
                source_executed.as_deref(),
                false,
                true,
                duration,
                &active,
            );
            (value, true)
        }
        ExecuteLoopEnd::Crashed(detail) => {
            runtime.kill_and_reap();
            let step_error = StepError {
                class: "RuntimeCrashed".to_string(),
                message: truncated_message(&detail),
                phase: "execute".to_string(),
            };
            let value = execute_result_value(
                "error",
                Some(&step_error),
                extraction_value,
                source_executed.as_deref(),
                false,
                false,
                duration,
                &active,
            );
            (value, true)
        }
    };
    if terminate {
        *runner_terminated = true;
    }
    Ok((value, terminate))
}

fn extraction_object(outcome: &ExtractOutcome) -> Value {
    let error = outcome.error.as_ref().map(|error| {
        json!({
            "class": error.class,
            "message": error.message,
            "phase": "extract",
        })
    });
    let mut map = Map::new();
    map.insert(
        "method".to_string(),
        Value::String(outcome.method.as_str().to_string()),
    );
    map.insert(
        "code".to_string(),
        outcome
            .code
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    if let Some(error) = error {
        map.insert("error".to_string(), error);
    }
    Value::Object(map)
}

fn extract_step_value(outcome: &ExtractOutcome) -> Value {
    let status = if outcome.error.is_some() {
        "error"
    } else if outcome.code.is_some() {
        "extracted"
    } else {
        "none"
    };
    let error = outcome.error.as_ref().map(|error| {
        json!({
            "class": error.class,
            "message": error.message,
            "phase": "extract",
        })
    });
    json!({
        "kind": "extract",
        "status": status,
        "method": outcome.method.as_str(),
        "code": outcome.code,
        "error": error,
    })
}

/// Run a validated scenario value. Public for tests and embedding.
pub fn run_scenario(
    input: &Value,
    node: Option<&str>,
    python: Option<&str>,
    runtimes_dir_override: Option<&str>,
) -> Result<Value, HarnessError> {
    let scenario_start = Instant::now();
    let scenario = validate_input(input).map_err(HarnessError::new)?;
    let runtimes_dir = resolve_runtimes_dir(runtimes_dir_override).map_err(HarnessError::new)?;
    let (executable, tools) = match scenario.language {
        Language::JavaScript => {
            let executable = resolve_node_executable(node).map_err(HarnessError::new)?;
            let tools = CompileTools {
                node_executable: Some(executable.clone()),
                python_executable: None,
                runtimes_dir: runtimes_dir.clone(),
            };
            (executable, tools)
        }
        Language::Python => {
            let executable = resolve_python_executable(python).map_err(HarnessError::new)?;
            let tools = CompileTools {
                node_executable: None,
                python_executable: Some(executable.clone()),
                runtimes_dir: runtimes_dir.clone(),
            };
            (executable, tools)
        }
    };

    let keep_tmp = std::env::var("GKH_CODE_MODE_KEEP_TMP")
        .map(|value| value == "1")
        .unwrap_or(false);
    let temp_root_path = create_temp_root().map_err(HarnessError::new)?;
    let temp_root = TempRoot {
        path: temp_root_path.clone(),
        keep: keep_tmp,
    };
    let workspace = temp_root.path.join(&scenario.workspace.name);
    fs::create_dir_all(&workspace)
        .map_err(|e| HarnessError::new(format!("create workspace: {e}")))?;
    let workspace = fs::canonicalize(&workspace)
        .map_err(|e| HarnessError::new(format!("canonicalize workspace: {e}")))?;
    let workspace_str = workspace.to_string_lossy().into_owned();
    let temp_root_str = temp_root.path.to_string_lossy().into_owned();
    let mut session_env = build_session_env(&temp_root_str, &scenario.session.session_id);
    for (key, value) in &scenario.session.env {
        session_env.insert(key.clone(), value.clone());
    }
    setup_fixture(&scenario, &temp_root.path, &workspace, &session_env)
        .map_err(HarnessError::new)?;

    let atheneum_path = absolute_lexical(&temp_root.path.join(&scenario.session.atheneum_db_rel));
    if !atheneum_path.starts_with(&temp_root.path) {
        return err("input.session.atheneum_db_rel escapes the scenario temp root");
    }

    let (runner_spec, flags, runtime_kind) = build_runner_spec(
        scenario.language,
        &executable,
        &runtimes_dir,
        &temp_root.path,
        scenario.limits,
    )?;
    let mut runtime = Runtime::spawn(runner_spec).map_err(HarnessError::new)?;
    let initialize_info = match initialize_runner(&mut runtime, scenario.language, scenario.limits)
    {
        Ok(info) => info,
        Err(error) => {
            runtime.kill_and_reap();
            return Err(error);
        }
    };

    let mut kernel = Kernel::new(
        workspace_str.clone(),
        atheneum_path,
        scenario.session.session_id.clone(),
        session_env,
    );

    let mut steps: Vec<Value> = Vec::with_capacity(scenario.steps.len());
    let mut runner_terminated = false;
    for (index, step) in scenario.steps.iter().enumerate() {
        match step {
            StepSpec::Extract { response_text } => {
                let outcome = extract(scenario.language, response_text, &tools);
                steps.push(extract_step_value(&outcome));
            }
            StepSpec::Execute { .. } => {
                let (value, _terminate) = execute_step(
                    &mut runtime,
                    &mut kernel,
                    &scenario,
                    index,
                    step,
                    &tools,
                    &mut runner_terminated,
                )?;
                steps.push(value);
            }
        }
    }

    if !runner_terminated {
        shutdown_runner(&mut runtime);
    }
    kernel.shutdown();
    let snapshot = snapshot_workspace(&workspace).map_err(HarnessError::new)?;

    let mut top_status = "ok";
    let mut totals_k_calls = 0u64;
    let mut totals_output_bytes = 0u64;
    let mut totals_observation = 0u64;
    let mut all_receipts: HashSet<String> = HashSet::new();
    for step in &steps {
        if step.get("kind").and_then(Value::as_str) != Some("execute") {
            continue;
        }
        let status = step.get("status").and_then(Value::as_str).unwrap_or("ok");
        if status == "timeout" {
            top_status = "timeout";
        } else if status == "error" && top_status != "timeout" {
            top_status = "error";
        }
        totals_k_calls += step.get("call_count").and_then(Value::as_u64).unwrap_or(0);
        totals_output_bytes += step
            .get("output_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        totals_observation += step
            .get("observation_token_estimate")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(receipts) = step.get("receipts").and_then(Value::as_array) {
            for receipt in receipts {
                if let Some(sha) = receipt.get("sha256").and_then(Value::as_str) {
                    all_receipts.insert(sha.to_string());
                }
            }
        }
    }

    let totals_duration = scenario_start.elapsed().as_millis() as u64;
    let result = json!({
        "schema_version": crate::RESULT_SCHEMA_VERSION,
        "scenario_id": scenario.id,
        "language": scenario.language.as_str(),
        "runtime": {
            "kind": runtime_kind,
            "version": initialize_info.version,
            "permission_model": initialize_info.permission_model,
            "flags": flags,
        },
        "session": {
            "workspace_name": scenario.workspace.name,
            "session_id": scenario.session.session_id,
        },
        "steps": steps,
        "status": top_status,
        "totals": {
            "duration_ms": totals_duration,
            "k_calls": totals_k_calls,
            "receipt_count": all_receipts.len() as u64,
            "observation_token_estimate": totals_observation,
            "output_bytes": totals_output_bytes,
        },
        "snapshot": {
            "workspace_files": snapshot,
        },
    });
    drop(temp_root);
    Ok(result)
}

/// Read, parse and run an input JSON file.
pub fn run_input_file(
    input_path: &Path,
    node: Option<&str>,
    python: Option<&str>,
    runtimes_dir: Option<&str>,
) -> Result<Value, HarnessError> {
    let text = fs::read_to_string(input_path)
        .map_err(|e| HarnessError::new(format!("read input {}: {e}", input_path.display())))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| HarnessError::new(format!("invalid JSON input: {e}")))?;
    run_scenario(&value, node, python, runtimes_dir)
}

/// Extraction CLI: resolve the language runtime, compile-check candidates, and
/// return `extract.schema.json` output.
pub fn extract_text(
    language: Language,
    text: &str,
    node: Option<&str>,
    python: Option<&str>,
    runtimes_dir_override: Option<&str>,
) -> Result<Value, HarnessError> {
    let runtimes_dir = resolve_runtimes_dir(runtimes_dir_override).map_err(HarnessError::new)?;
    let tools = match language {
        Language::JavaScript => CompileTools {
            node_executable: Some(resolve_node_executable(node).map_err(HarnessError::new)?),
            python_executable: None,
            runtimes_dir,
        },
        Language::Python => CompileTools {
            node_executable: None,
            python_executable: Some(resolve_python_executable(python).map_err(HarnessError::new)?),
            runtimes_dir,
        },
    };
    let outcome = extract(language, text, &tools);
    let status = if outcome.error.is_some() {
        "error"
    } else if outcome.code.is_some() {
        "extracted"
    } else {
        "none"
    };
    let error = outcome.error.as_ref().map(|error| {
        json!({
            "class": error.class,
            "message": error.message,
        })
    });
    Ok(json!({
        "schema_version": crate::EXTRACT_SCHEMA_VERSION,
        "language": language.as_str(),
        "status": status,
        "method": outcome.method.as_str(),
        "code": outcome.code,
        "error": error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unsealed_receipt() -> CommandReceipt {
        CommandReceipt::new(
            vec![
                "read".to_string(),
                "a.txt".to_string(),
                "--lines=1-1".to_string(),
            ],
            "/tmp/ws".to_string(),
            0,
            "read 1 lines (1-1) from a.txt".to_string(),
            String::new(),
            "2026-01-01T00:00:00+00:00".to_string(),
            1,
        )
    }

    #[test]
    fn unsealed_receipt_audit_copy_is_sealed_with_empty_prev() {
        let copy = sealed_receipt_copy(&unsealed_receipt());
        assert!(!copy["sha256"].as_str().unwrap_or("").is_empty());
        assert_eq!(copy["prev_sha256"], "");
        let parsed = CommandReceipt::from_value(&copy).unwrap();
        assert!(parsed.is_seal_valid());
        // Deterministic: the same source receipt yields the same audit copy.
        assert_eq!(copy, sealed_receipt_copy(&unsealed_receipt()));
    }

    #[test]
    fn already_sealed_receipt_audit_copy_preserves_existing_seal() {
        let sealed = unsealed_receipt().seal("previous-seal");
        let copy = sealed_receipt_copy(&sealed);
        assert_eq!(copy, sealed.to_value());
        assert_eq!(copy["prev_sha256"], "previous-seal");
        let parsed = CommandReceipt::from_value(&copy).unwrap();
        assert!(parsed.is_seal_valid());
    }

    #[test]
    fn duplicate_receipt_audit_copies_share_sealed_sha_for_dedup() {
        let receipt = unsealed_receipt();
        let first = sealed_receipt_copy(&receipt);
        let second = sealed_receipt_copy(&receipt);
        assert_eq!(first["sha256"], second["sha256"]);
        let mut seen = HashSet::new();
        assert!(seen.insert(first["sha256"].as_str().unwrap().to_string()));
        assert!(!seen.insert(second["sha256"].as_str().unwrap().to_string()));
    }
}
