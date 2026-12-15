//! Scenario runner: schema validation, isolated fixture/session setup,
//! operation dispatch, snapshots, and raw result JSON.
//!
//! Mirrors `phase2/parity/oracle_runner.py` and `PARITY_CONTRACT.md` §3/§4/§6.
//! No expected outputs are loaded; the differential harness compares runs.

use crate::error::KernelError;
use crate::json::{pretty_json, python_repr, sha256_hex};
use crate::kernel::{py_splitlines, resolve_path_strict_false, Kernel};
use crate::ledger;
use crate::receipts::{run_command, CommandReceipt};
use crate::responses::{make_response, Provenance, Response};
use crate::sqlite::{Connection, Step};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

/// Harness/scenario error -> CLI exit code 2.
#[derive(Debug, Clone)]
pub struct ScenarioError(pub String);

impl fmt::Display for ScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ScenarioError {}

impl From<KernelError> for ScenarioError {
    fn from(value: KernelError) -> Self {
        ScenarioError(value.message().to_string())
    }
}

type SResult<T> = Result<T, ScenarioError>;

// ---------------------------------------------------------------------------
// Schema validation (stdlib/manual equivalent of scenario.schema.json)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Kind {
    Str,
    Int,
    Bool,
    Num,
    StrNull,
    IntNull,
    Obj,
    StrArr,
    AnyArr,
    StrMap,
    ReceiptArr,
    Claims,
    Cmd,
}

impl Kind {
    fn check(self, value: &Value) -> bool {
        match self {
            Kind::Str => value.is_string(),
            Kind::Int => value.as_i64().is_some() || value.as_u64().is_some(),
            Kind::Bool => value.is_boolean(),
            Kind::Num => value.is_number(),
            Kind::StrNull => value.is_string() || value.is_null(),
            Kind::IntNull => {
                value.is_null() || value.as_i64().is_some() || value.as_u64().is_some()
            }
            Kind::Obj => value.is_object(),
            Kind::StrArr => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
            Kind::AnyArr => value.is_array(),
            Kind::StrMap => value
                .as_object()
                .is_some_and(|map| map.values().all(Value::is_string)),
            Kind::ReceiptArr => value.as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|item| validate_receipt_input(item).is_ok())
            }),
            Kind::Claims => match value {
                Value::Null => true,
                Value::Array(items) => items.iter().all(validate_claim),
                _ => false,
            },
            Kind::Cmd => match value {
                Value::String(_) => true,
                Value::Array(items) => !items.is_empty() && items.iter().all(Value::is_string),
                _ => false,
            },
        }
    }
}

fn validate_claim(claim: &Value) -> bool {
    let Some(obj) = claim.as_object() else {
        return false;
    };
    let allowed = ["command", "expected_substring"];
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return false;
    }
    obj.get("command").is_some_and(Value::is_string)
        && obj.get("expected_substring").is_some_and(Value::is_string)
}

fn validate_receipt_input(value: &Value) -> std::result::Result<(), String> {
    let Some(obj) = value.as_object() else {
        return Err("receiptInput must be an object".to_string());
    };
    let allowed = [
        "argv",
        "cwd",
        "returncode",
        "stdout",
        "stderr",
        "started_at",
        "duration_ms",
        "timed_out",
        "stdin",
        "sha256",
        "prev_sha256",
    ];
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("receiptInput has unexpected key {key:?}"));
        }
    }
    let required = [
        "argv",
        "cwd",
        "returncode",
        "stdout",
        "stderr",
        "started_at",
        "duration_ms",
    ];
    for key in required {
        if !obj.contains_key(key) {
            return Err(format!("receiptInput missing required key {key:?}"));
        }
    }
    let argv_ok = obj
        .get("argv")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(Value::is_string));
    if !argv_ok {
        return Err("receiptInput.argv must be an array of strings".to_string());
    }
    for key in ["cwd", "stdout", "stderr", "started_at"] {
        if !obj.get(key).is_some_and(Value::is_string) {
            return Err(format!("receiptInput.{key} must be a string"));
        }
    }
    if !obj
        .get("returncode")
        .is_some_and(|v| v.as_i64().is_some() || v.as_u64().is_some())
    {
        return Err("receiptInput.returncode must be an integer".to_string());
    }
    if !obj
        .get("duration_ms")
        .and_then(Value::as_i64)
        .is_some_and(|v| v >= 0)
    {
        return Err("receiptInput.duration_ms must be a non-negative integer".to_string());
    }
    if let Some(v) = obj.get("timed_out") {
        if !v.is_boolean() {
            return Err("receiptInput.timed_out must be a boolean".to_string());
        }
    }
    for key in ["stdin", "sha256", "prev_sha256"] {
        if let Some(v) = obj.get(key) {
            if !v.is_string() {
                return Err(format!("receiptInput.{key} must be a string"));
            }
        }
    }
    Ok(())
}

fn verify_args(
    args: &Value,
    required: &[(&str, Kind)],
    optional: &[(&str, Kind)],
) -> std::result::Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Err("args must be an object".to_string());
    };
    for (key, _) in required {
        if !obj.contains_key(*key) {
            return Err(format!("args missing required key {key:?}"));
        }
    }
    for (key, value) in obj {
        let kind = required
            .iter()
            .chain(optional.iter())
            .find(|(name, _)| name == key)
            .map(|(_, kind)| *kind);
        let Some(kind) = kind else {
            return Err(format!("args has unexpected key {key:?}"));
        };
        if !kind.check(value) {
            return Err(format!("args.{key} has invalid type"));
        }
    }
    Ok(())
}

fn validate_operation(op: &Value) -> std::result::Result<(), String> {
    let Some(obj) = op.as_object() else {
        return Err("operation must be an object".to_string());
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "id" | "op" | "args") {
            return Err(format!("operation has unexpected key {key:?}"));
        }
    }
    if let Some(id) = obj.get("id") {
        if !(id.is_string() || id.is_null()) {
            return Err("operation.id must be string or null".to_string());
        }
    }
    let Some(name) = obj.get("op").and_then(Value::as_str) else {
        return Err("operation.op must be a string".to_string());
    };
    type ArgSpec = (
        bool,
        &'static [(&'static str, Kind)],
        &'static [(&'static str, Kind)],
    );
    let (requires_args, required, optional): ArgSpec = match name {
        "context_set_root_invariants" => (true, &[("invariants", Kind::StrArr)], &[]),
        "context_open_thread" => (
            true,
            &[("thread_id", Kind::Str), ("title", Kind::Str)],
            &[("invariants", Kind::StrArr)],
        ),
        "context_add_node" => (
            true,
            &[
                ("node_id", Kind::Str),
                ("kind", Kind::Str),
                ("label", Kind::Str),
            ],
            &[("payload", Kind::Obj), ("thread_id", Kind::StrNull)],
        ),
        "context_add_edge" => (
            true,
            &[
                ("from_node", Kind::Str),
                ("to_node", Kind::Str),
                ("relation", Kind::Str),
            ],
            &[("weight", Kind::Num)],
        ),
        "context_inspect_node" => (
            true,
            &[("node_id", Kind::Str)],
            &[("archive_db", Kind::StrNull)],
        ),
        "context_compile" => (false, &[], &[("max_tokens", Kind::Int)]),
        "context_close_thread" => (
            true,
            &[("thread_id", Kind::Str), ("summary", Kind::Str)],
            &[("archive_db", Kind::StrNull)],
        ),
        "context_recall_thread" => (
            true,
            &[("thread_id", Kind::Str)],
            &[("archive_db", Kind::StrNull)],
        ),
        "context_export_subthread" => (true, &[("thread_id", Kind::Str)], &[]),
        "context_merge_subthread" => (
            true,
            &[("subthread", Kind::Obj)],
            &[("parent_thread_id", Kind::StrNull)],
        ),
        "context_archive_rejected" => (
            true,
            &[("subthread", Kind::Obj), ("reason", Kind::Str)],
            &[("archive_db", Kind::StrNull)],
        ),
        "verb_status" => (false, &[], &[("budget", Kind::Int)]),
        "verb_read" => (
            true,
            &[("path", Kind::Str)],
            &[
                ("start", Kind::IntNull),
                ("end", Kind::IntNull),
                ("start_line", Kind::IntNull),
                ("end_line", Kind::IntNull),
                ("budget", Kind::Int),
            ],
        ),
        "verb_write" => (
            true,
            &[("path", Kind::Str), ("content", Kind::Str)],
            &[("overwrite", Kind::Bool), ("budget", Kind::Int)],
        ),
        "verb_patch" => (
            true,
            &[
                ("path", Kind::Str),
                ("target", Kind::Str),
                ("replacement", Kind::Str),
            ],
            &[("budget", Kind::Int)],
        ),
        "verb_edit" => (
            true,
            &[("path", Kind::Str)],
            &[
                ("search", Kind::Str),
                ("replace", Kind::Str),
                ("target", Kind::Str),
                ("replacement", Kind::Str),
                ("budget", Kind::Int),
            ],
        ),
        "verb_exec" => (
            true,
            &[("cmd", Kind::Cmd)],
            &[("timeout", Kind::Int), ("budget", Kind::Int)],
        ),
        "verb_search" => (
            true,
            &[("pattern", Kind::Str)],
            &[
                ("path", Kind::Str),
                ("include_tests", Kind::Bool),
                ("context_lines", Kind::Int),
                ("budget", Kind::Int),
            ],
        ),
        "verb_audit_deliverables" => (
            true,
            &[("path", Kind::Str)],
            &[
                ("claims", Kind::Claims),
                ("budget", Kind::Int),
                ("scan_scope", Kind::Str),
            ],
        ),
        "verb_open_thread" => (
            true,
            &[("thread_id", Kind::Str), ("title", Kind::Str)],
            &[("invariants", Kind::StrArr), ("budget", Kind::Int)],
        ),
        "verb_close_thread" => (
            true,
            &[("thread_id", Kind::Str), ("summary", Kind::Str)],
            &[("archive_db_path", Kind::StrNull), ("budget", Kind::Int)],
        ),
        "verb_recall_thread" => (
            true,
            &[("thread_id", Kind::Str)],
            &[("archive_db_path", Kind::StrNull), ("budget", Kind::Int)],
        ),
        "verb_inspect_node" => (
            true,
            &[("node_id", Kind::Str)],
            &[("archive_db_path", Kind::StrNull), ("budget", Kind::Int)],
        ),
        "verb_compile_context" => (
            false,
            &[],
            &[("max_tokens", Kind::Int), ("budget", Kind::Int)],
        ),
        "verb_list_plugins" => (false, &[], &[("budget", Kind::Int)]),
        "plugin_manifest" => (true, &[("plugin", Kind::Str)], &[]),
        "plugin_invoke" => (
            true,
            &[("plugin", Kind::Str), ("verb", Kind::Str)],
            &[("args", Kind::Obj), ("budget", Kind::Int)],
        ),
        "response_make" => (
            true,
            &[
                ("verb", Kind::Str),
                ("payload", Kind::Obj),
                ("budget", Kind::Int),
            ],
            &[
                ("receipts", Kind::ReceiptArr),
                ("dbs", Kind::Obj),
                ("git_head", Kind::StrNull),
            ],
        ),
        "provenance_create" => (
            true,
            &[
                ("timestamp", Kind::Str),
                ("commands", Kind::AnyArr),
                ("dbs", Kind::Obj),
                ("git_head", Kind::StrNull),
            ],
            &[],
        ),
        "receipt_seal" => (
            true,
            &[("receipt", Kind::Obj)],
            &[("prev_sha256", Kind::Str)],
        ),
        "receipt_run" => (
            true,
            &[("argv", Kind::StrArr)],
            &[
                ("cwd", Kind::Str),
                ("timeout", Kind::Int),
                ("input_text", Kind::StrNull),
                ("env", Kind::StrMap),
            ],
        ),
        "ledger_append" => (
            true,
            &[
                ("session_id", Kind::Str),
                ("kind", Kind::Str),
                ("payload", Kind::Obj),
            ],
            &[
                ("verdict", Kind::StrNull),
                ("receipts", Kind::ReceiptArr),
                ("budget", Kind::Int),
            ],
        ),
        "ledger_verify" => (true, &[("session_id", Kind::Str)], &[("budget", Kind::Int)]),
        "ledger_hash_receipt" => (true, &[("receipt", Kind::Obj)], &[]),
        "ledger_hash_entry" => (true, &[("entry", Kind::Obj)], &[]),
        _ => return Err(format!("unknown operation {name:?}")),
    };
    if requires_args {
        let Some(args) = obj.get("args") else {
            return Err(format!("operation {name:?} requires args"));
        };
        verify_args(args, required, optional)?;
    } else if let Some(args) = obj.get("args") {
        verify_args(args, required, optional)?;
    }
    if name == "verb_audit_deliverables" {
        if let Some(scope) = obj
            .get("args")
            .and_then(Value::as_object)
            .and_then(|a| a.get("scan_scope"))
        {
            match scope.as_str() {
                Some("diff") | Some("repo") => {}
                _ => return Err("args.scan_scope must be 'diff' or 'repo'".to_string()),
            }
        }
    }
    if name == "receipt_run" {
        if let Some(arr) = obj
            .get("args")
            .and_then(Value::as_object)
            .and_then(|a| a.get("argv"))
            .and_then(Value::as_array)
        {
            if arr.is_empty() {
                return Err("args.argv must have at least 1 item".to_string());
            }
        }
    }
    if name == "receipt_seal" {
        if let Some(receipt) = obj
            .get("args")
            .and_then(Value::as_object)
            .and_then(|a| a.get("receipt"))
        {
            validate_receipt_input(receipt)?;
        }
    }
    Ok(())
}

fn validate_string_map(value: &Value, label: &str) -> std::result::Result<(), String> {
    let Some(obj) = value.as_object() else {
        return Err(format!("{label} must be an object"));
    };
    if !obj.values().all(Value::is_string) {
        return Err(format!("{label} values must be strings"));
    }
    Ok(())
}

/// Validate a scenario against the normative `scenario.schema.json` shape.
pub fn validate_scenario(scenario: &Value) -> std::result::Result<(), String> {
    let Some(root) = scenario.as_object() else {
        return Err("scenario JSON root must be an object".to_string());
    };
    let allowed_root = [
        "schema_version",
        "id",
        "description",
        "session",
        "fixture",
        "operations",
    ];
    for key in root.keys() {
        if !allowed_root.contains(&key.as_str()) {
            return Err(format!("unexpected root property {key:?}"));
        }
    }
    for key in allowed_root {
        if !root.contains_key(key) {
            return Err(format!("missing required root property {key:?}"));
        }
    }
    if root.get("schema_version").and_then(Value::as_str) != Some("gkh-scenario/1.0") {
        return Err("schema_version must be 'gkh-scenario/1.0'".to_string());
    }
    let Some(id) = root.get("id").and_then(Value::as_str) else {
        return Err("id must be a string".to_string());
    };
    if id.is_empty()
        || !id
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err("id does not match required pattern".to_string());
    }
    if !root
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return Err("description must be a non-empty string".to_string());
    }
    let Some(session) = root.get("session").and_then(Value::as_object) else {
        return Err("session must be an object".to_string());
    };
    for (key, value) in session {
        match key.as_str() {
            "workspace_name" => {
                let Some(s) = value.as_str() else {
                    return Err("session.workspace_name must be a string".to_string());
                };
                if s.is_empty()
                    || !s
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                {
                    return Err("session.workspace_name invalid".to_string());
                }
            }
            "session_id" => {
                if !value.as_str().is_some_and(|s| !s.is_empty()) {
                    return Err("session.session_id must be a non-empty string".to_string());
                }
            }
            "atheneum_db_rel" => {
                if !value.as_str().is_some_and(|s| !s.is_empty()) {
                    return Err("session.atheneum_db_rel must be a non-empty string".to_string());
                }
            }
            _ => return Err(format!("session has unexpected property {key:?}")),
        }
    }
    let Some(fixture) = root.get("fixture").and_then(Value::as_object) else {
        return Err("fixture must be an object".to_string());
    };
    let allowed_fixture = [
        "workspace_files",
        "workspace_binary_hex",
        "workspace_executables",
        "workspace_dirs",
        "symlinks",
        "home_files",
        "bin_files",
        "temp_files",
        "git",
    ];
    for (key, value) in fixture {
        if !allowed_fixture.contains(&key.as_str()) {
            return Err(format!("fixture has unexpected property {key:?}"));
        }
        match key.as_str() {
            "workspace_files"
            | "workspace_executables"
            | "symlinks"
            | "home_files"
            | "bin_files"
            | "temp_files" => validate_string_map(value, &format!("fixture.{key}"))?,
            "workspace_binary_hex" => {
                validate_string_map(value, "fixture.workspace_binary_hex")?;
                if let Some(obj) = value.as_object() {
                    for (rel, v) in obj {
                        let s = v.as_str().unwrap_or("");
                        if s.len() % 2 != 0 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
                            return Err(format!("fixture.workspace_binary_hex.{rel} invalid hex"));
                        }
                    }
                }
            }
            "workspace_dirs" => {
                let ok = value
                    .as_array()
                    .is_some_and(|items| items.iter().all(Value::is_string));
                if !ok {
                    return Err("fixture.workspace_dirs must be an array of strings".to_string());
                }
            }
            "git" => {
                let Some(git) = value.as_object() else {
                    return Err("fixture.git must be an object".to_string());
                };
                for (gkey, gval) in git {
                    match gkey.as_str() {
                        "init" | "commit_all" => {
                            if !gval.is_boolean() {
                                return Err(format!("fixture.git.{gkey} must be boolean"));
                            }
                        }
                        "branch" | "commit_message" | "user_name" | "user_email"
                        | "author_date" | "committer_date" => {
                            if !gval.is_string() {
                                return Err(format!("fixture.git.{gkey} must be string"));
                            }
                        }
                        _ => return Err(format!("fixture.git has unexpected property {gkey:?}")),
                    }
                }
            }
            _ => {}
        }
    }
    let Some(ops) = root.get("operations").and_then(Value::as_array) else {
        return Err("operations must be an array".to_string());
    };
    if ops.is_empty() {
        return Err("operations must contain at least one item".to_string());
    }
    for op in ops {
        validate_operation(op)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Environment / fixture setup
// ---------------------------------------------------------------------------

const SCRUB_PREFIXES: [&str; 5] = ["GKH_", "GIT_", "PYTHON", "ATHENEUM", "MAGALLAN"];
const SCRUB_EXACT: [&str; 3] = ["VIRTUAL_ENV", "CONDA_PREFIX", "OLDPWD"];

pub fn build_session_env(tmp_root: &str, session_id: &str) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.retain(|key, _| {
        !SCRUB_EXACT.contains(&key.as_str())
            && !SCRUB_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
    });
    let inherited_path = env
        .get("PATH")
        .cloned()
        .unwrap_or_else(|| "/usr/bin:/bin".to_string());
    let home = Path::new(tmp_root).join("home");
    let tmp_dir = Path::new(tmp_root).join("tmp");
    let bin_dir = Path::new(tmp_root).join("bin");
    env.insert("HOME".to_string(), home.to_string_lossy().into_owned());
    env.insert("TMPDIR".to_string(), tmp_dir.to_string_lossy().into_owned());
    env.insert(
        "PATH".to_string(),
        format!("{}:{inherited_path}", bin_dir.to_string_lossy()),
    );
    env.insert("GIT_CEILING_DIRECTORIES".to_string(), tmp_root.to_string());
    env.insert("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string());
    env.insert("LC_ALL".to_string(), "C".to_string());
    env.insert("LANG".to_string(), "C".to_string());
    env.insert("TZ".to_string(), "UTC".to_string());
    env.insert("COLUMNS".to_string(), "80".to_string());
    env.insert("GKH_SESSION_ID".to_string(), session_id.to_string());
    env.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string());
    env.insert("PYTHONHASHSEED".to_string(), "0".to_string());
    env
}

fn write_text_mode(path: &Path, content: &str, mode: u32) -> SResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ScenarioError(format!("create dir {}: {e}", parent.display())))?;
    }
    fs::write(path, content.as_bytes())
        .map_err(|e| ScenarioError(format!("write {}: {e}", path.display())))?;
    set_mode(path, mode)
}

fn write_bytes_mode(path: &Path, content: &[u8], mode: u32) -> SResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ScenarioError(format!("create dir {}: {e}", parent.display())))?;
    }
    fs::write(path, content)
        .map_err(|e| ScenarioError(format!("write {}: {e}", path.display())))?;
    set_mode(path, mode)
}

fn set_mode(path: &Path, mode: u32) -> SResult<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| ScenarioError(format!("chmod {}: {e}", path.display())))
}

fn fixture_command(argv: &[&str], cwd: &Path, env: &HashMap<String, String>) -> SResult<Output> {
    Command::new(argv.first().copied().unwrap_or(""))
        .args(argv.iter().skip(1))
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .output()
        .map_err(|e| ScenarioError(format!("fixture command {argv:?} failed to spawn: {e}")))
}

fn setup_fixture(
    scenario: &Value,
    tmp_root: &Path,
    workspace: &Path,
    session_env: &HashMap<String, String>,
) -> SResult<()> {
    let fixture = scenario
        .get("fixture")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let home = tmp_root.join("home");
    let tmpdir = tmp_root.join("tmp");
    let bindir = tmp_root.join("bin");
    for dir in [&home, &tmpdir, &bindir, workspace] {
        fs::create_dir_all(dir)
            .map_err(|e| ScenarioError(format!("create dir {}: {e}", dir.display())))?;
    }
    let get_map = |key: &str| -> Map<String, Value> {
        fixture
            .get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    for (rel, content) in get_map("workspace_files") {
        write_text_mode(&workspace.join(&rel), content.as_str().unwrap_or(""), 0o644)?;
    }
    for (rel, content) in get_map("workspace_executables") {
        write_text_mode(&workspace.join(&rel), content.as_str().unwrap_or(""), 0o755)?;
    }
    for (rel, hex_text) in get_map("workspace_binary_hex") {
        let data = hex::decode(hex_text.as_str().unwrap_or(""))
            .map_err(|e| ScenarioError(format!("invalid hex for {rel}: {e}")))?;
        write_bytes_mode(&workspace.join(&rel), &data, 0o644)?;
    }
    if let Some(dirs) = fixture.get("workspace_dirs").and_then(Value::as_array) {
        for rel in dirs {
            let path = workspace.join(rel.as_str().unwrap_or(""));
            fs::create_dir_all(&path)
                .map_err(|e| ScenarioError(format!("create dir {}: {e}", path.display())))?;
        }
    }
    for (rel, content) in get_map("home_files") {
        write_text_mode(&home.join(&rel), content.as_str().unwrap_or(""), 0o644)?;
    }
    for (rel, content) in get_map("bin_files") {
        write_text_mode(&bindir.join(&rel), content.as_str().unwrap_or(""), 0o755)?;
    }
    for (rel, content) in get_map("temp_files") {
        write_text_mode(&tmp_root.join(&rel), content.as_str().unwrap_or(""), 0o644)?;
    }
    for (rel, target) in get_map("symlinks") {
        let link_path = workspace.join(&rel);
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ScenarioError(format!("create dir {}: {e}", parent.display())))?;
        }
        std::os::unix::fs::symlink(target.as_str().unwrap_or(""), &link_path)
            .map_err(|e| ScenarioError(format!("symlink {}: {e}", link_path.display())))?;
    }
    if let Some(git) = fixture.get("git").and_then(Value::as_object) {
        let init = git.get("init").and_then(Value::as_bool).unwrap_or(true);
        if init {
            let branch = git.get("branch").and_then(Value::as_str).unwrap_or("main");
            let commit_message = git
                .get("commit_message")
                .and_then(Value::as_str)
                .unwrap_or("initial fixture");
            let user_name = git
                .get("user_name")
                .and_then(Value::as_str)
                .unwrap_or("GKH Parity");
            let user_email = git
                .get("user_email")
                .and_then(Value::as_str)
                .unwrap_or("parity@example.invalid");
            let author_date = git
                .get("author_date")
                .and_then(Value::as_str)
                .unwrap_or("2026-01-01T00:00:00+00:00");
            let committer_date = git
                .get("committer_date")
                .and_then(Value::as_str)
                .unwrap_or("2026-01-01T00:00:00+00:00");
            let mut git_env = session_env.clone();
            git_env.insert("GIT_AUTHOR_NAME".to_string(), user_name.to_string());
            git_env.insert("GIT_AUTHOR_EMAIL".to_string(), user_email.to_string());
            git_env.insert("GIT_COMMITTER_NAME".to_string(), user_name.to_string());
            git_env.insert("GIT_COMMITTER_EMAIL".to_string(), user_email.to_string());
            git_env.insert("GIT_AUTHOR_DATE".to_string(), author_date.to_string());
            git_env.insert("GIT_COMMITTER_DATE".to_string(), committer_date.to_string());
            let proc = fixture_command(&["git", "init", "-b", branch], workspace, &git_env)?;
            if !proc.status.success() {
                let proc2 = fixture_command(&["git", "init"], workspace, &git_env)?;
                if !proc2.status.success() {
                    return Err(ScenarioError(format!(
                        "git init failed: {}",
                        String::from_utf8_lossy(&proc2.stderr)
                    )));
                }
                let proc3 =
                    fixture_command(&["git", "checkout", "-b", branch], workspace, &git_env)?;
                if !proc3.status.success() {
                    return Err(ScenarioError(format!(
                        "git checkout -b failed: {}",
                        String::from_utf8_lossy(&proc3.stderr)
                    )));
                }
            }
            for argv in [
                vec!["git", "add", "-A"],
                vec!["git", "commit", "-m", commit_message],
            ] {
                let proc = fixture_command(&argv, workspace, &git_env)?;
                if !proc.status.success() {
                    return Err(ScenarioError(format!(
                        "fixture command {argv:?} failed rc={}: {}",
                        proc.status.code().unwrap_or(-1),
                        String::from_utf8_lossy(&proc.stderr).trim()
                    )));
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Paths and dispatch helpers
// ---------------------------------------------------------------------------

fn resolve_ws_path_string(workspace: &str, value: &str) -> String {
    let p = Path::new(value);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(workspace).join(p)
    };
    resolve_path_strict_false(&joined)
        .to_string_lossy()
        .into_owned()
}

fn archive_arg(args: &Map<String, Value>, key: &str, workspace: &str) -> Option<String> {
    match args.get(key) {
        Some(Value::String(s)) => Some(resolve_ws_path_string(workspace, s)),
        _ => None,
    }
}

fn args_str<'a>(args: &'a Map<String, Value>, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn args_int(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn args_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn args_opt_str(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

fn args_opt_i64(args: &Map<String, Value>, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn args_str_vec(args: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

fn project_node(node: &crate::context_graph::ContextNode) -> Value {
    node.to_value()
}

fn project_thread(thread: &crate::context_graph::Thread) -> Value {
    thread.to_value()
}

fn project_edge(edge: &crate::context_graph::ContextEdge) -> Value {
    edge.to_value()
}

struct OpError {
    error_type: String,
    error_message: String,
}

impl From<KernelError> for OpError {
    fn from(value: KernelError) -> Self {
        Self {
            error_type: value.error_type_name().to_string(),
            error_message: value.message().to_string(),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "dispatch outcome is short-lived and carries Response by value; boxing only adds indirection"
)]
enum OpOutcome {
    Response(Response),
    Value(Value),
}

fn response_result(op_id: Value, op_name: &str, resp: Response) -> Value {
    let validity: Vec<Value> = resp
        .provenance
        .commands
        .iter()
        .map(|receipt| {
            if receipt.sha256.is_empty() {
                Value::Null
            } else {
                Value::Bool(receipt.recompute_hash(&receipt.prev_sha256) == receipt.sha256)
            }
        })
        .collect();
    let mut map = Map::new();
    map.insert("id".to_string(), op_id);
    map.insert("op".to_string(), Value::String(op_name.to_string()));
    map.insert("status".to_string(), Value::String("ok".to_string()));
    map.insert("response".to_string(), Value::Object(resp.to_dict()));
    map.insert("response_ok".to_string(), Value::Bool(resp.ok()));
    map.insert(
        "response_repr".to_string(),
        Value::String(resp.repr_string()),
    );
    map.insert("response_str".to_string(), Value::String(resp.str_string()));
    map.insert("receipt_hash_validity".to_string(), Value::Array(validity));
    Value::Object(map)
}

fn value_result(op_id: Value, op_name: &str, value: Value) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), op_id);
    map.insert("op".to_string(), Value::String(op_name.to_string()));
    map.insert("status".to_string(), Value::String("ok".to_string()));
    map.insert("value".to_string(), value);
    Value::Object(map)
}

fn resolve_run_cwd(workspace: &str, raw: Option<&str>) -> std::result::Result<String, OpError> {
    let Some(raw) = raw else {
        return Ok(workspace.to_string());
    };
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(workspace).join(p)
    };
    let resolved = resolve_path_strict_false(&joined);
    let ws_resolved = resolve_path_strict_false(Path::new(workspace));
    if resolved == ws_resolved || resolved.starts_with(&ws_resolved) {
        Ok(resolved.to_string_lossy().into_owned())
    } else {
        Err(OpError {
            error_type: "HarnessError".to_string(),
            error_message: format!(
                "receipt_run cwd resolves outside workspace: {} -> {}",
                python_repr(raw),
                resolved.to_string_lossy()
            ),
        })
    }
}

fn dispatch_op(
    kernel: &mut Kernel,
    workspace: &str,
    session_env: &HashMap<String, String>,
    op: &Value,
) -> Value {
    let op_id = op.get("id").cloned().unwrap_or(Value::Null);
    let op_name = op
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let empty_args = Map::new();
    let args = op
        .get("args")
        .and_then(Value::as_object)
        .unwrap_or(&empty_args);
    let outcome: std::result::Result<OpOutcome, OpError> = (|| match op_name.as_str() {
        "context_set_root_invariants" => {
            let invariants = args_str_vec(args, "invariants").unwrap_or_default();
            kernel.context_graph.set_root_invariants(invariants);
            Ok(OpOutcome::Value(Value::Null))
        }
        "context_open_thread" => {
            let invariants = args.get("invariants").and_then(|v| {
                v.as_array().map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
            });
            let thread = kernel.context_graph.open_thread(
                args_str(args, "thread_id"),
                args_str(args, "title"),
                invariants,
            );
            Ok(OpOutcome::Value(project_thread(&thread)))
        }
        "context_add_node" => {
            let payload = args.get("payload").and_then(Value::as_object).cloned();
            let thread_id = args_opt_str(args, "thread_id");
            let node = kernel.context_graph.add_node(
                args_str(args, "node_id"),
                args_str(args, "kind"),
                args_str(args, "label"),
                payload,
                thread_id,
            )?;
            Ok(OpOutcome::Value(project_node(&node)))
        }
        "context_add_edge" => {
            let weight = args.get("weight").and_then(Value::as_f64).unwrap_or(1.0);
            let edge = kernel.context_graph.add_edge(
                args_str(args, "from_node"),
                args_str(args, "to_node"),
                args_str(args, "relation"),
                weight,
            )?;
            Ok(OpOutcome::Value(project_edge(&edge)))
        }
        "context_inspect_node" => {
            let archive = archive_arg(args, "archive_db", workspace);
            let value = kernel
                .context_graph
                .inspect_node(args_str(args, "node_id"), archive.as_deref())?;
            Ok(OpOutcome::Value(Value::Object(value)))
        }
        "context_compile" => {
            let max_tokens = args_int(args, "max_tokens", 4096);
            let value = kernel.context_graph.compile_context(max_tokens);
            Ok(OpOutcome::Value(Value::String(value)))
        }
        "context_close_thread" => {
            let archive = archive_arg(args, "archive_db", workspace);
            let value = kernel.context_graph.close_thread(
                args_str(args, "thread_id"),
                args_str(args, "summary"),
                archive.as_deref(),
            )?;
            Ok(OpOutcome::Value(Value::String(value)))
        }
        "context_recall_thread" => {
            let archive = archive_arg(args, "archive_db", workspace);
            let thread = kernel
                .context_graph
                .recall_thread(args_str(args, "thread_id"), archive.as_deref())?;
            Ok(OpOutcome::Value(project_thread(&thread)))
        }
        "context_export_subthread" => {
            let value = kernel
                .context_graph
                .export_subthread(args_str(args, "thread_id"))?;
            Ok(OpOutcome::Value(Value::Object(value)))
        }
        "context_merge_subthread" => {
            let subthread = args
                .get("subthread")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let parent = args_opt_str(args, "parent_thread_id");
            let thread = kernel
                .context_graph
                .merge_subthread(&subthread, parent.as_deref())?;
            Ok(OpOutcome::Value(project_thread(&thread)))
        }
        "context_archive_rejected" => {
            let subthread = args
                .get("subthread")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let archive = archive_arg(args, "archive_db", workspace);
            kernel.context_graph.archive_rejected_subthread(
                &subthread,
                args_str(args, "reason"),
                archive.as_deref(),
            )?;
            Ok(OpOutcome::Value(Value::Null))
        }
        "verb_status" => {
            let budget = args_int(args, "budget", 400);
            Ok(OpOutcome::Response(kernel.status(budget)))
        }
        "verb_read" => {
            let start = args_opt_i64(args, "start");
            let end = args_opt_i64(args, "end");
            let start_line = args_opt_i64(args, "start_line");
            let end_line = args_opt_i64(args, "end_line");
            let budget = args_int(args, "budget", 1200);
            let resp = kernel.read(
                args_str(args, "path"),
                start,
                end,
                start_line,
                end_line,
                budget,
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_write" => {
            let resp = kernel.write(
                args_str(args, "path"),
                args_str(args, "content"),
                args_bool(args, "overwrite", true),
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_patch" => {
            let resp = kernel.patch(
                args_str(args, "path"),
                args_str(args, "target"),
                args_str(args, "replacement"),
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_edit" => {
            let resp = kernel.edit(
                args_str(args, "path"),
                args_str(args, "search"),
                args_str(args, "replace"),
                args_str(args, "target"),
                args_str(args, "replacement"),
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_exec" => {
            let cmd = args
                .get("cmd")
                .cloned()
                .unwrap_or(Value::String(String::new()));
            let resp = kernel.exec(
                &cmd,
                args_int(args, "timeout", 30),
                args_int(args, "budget", 400),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_search" => {
            let resp = kernel.search(
                args_str(args, "pattern"),
                args.get("path").and_then(Value::as_str).unwrap_or("."),
                args_bool(args, "include_tests", false),
                args_int(args, "context_lines", 0),
                args_int(args, "budget", 1000),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_audit_deliverables" => {
            let claims = args.get("claims").filter(|v| !v.is_null());
            let resp = kernel.audit_deliverables(
                args_str(args, "path"),
                claims,
                args_int(args, "budget", 1200),
                args.get("scan_scope")
                    .and_then(Value::as_str)
                    .unwrap_or("diff"),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_open_thread" => {
            let invariants = args_str_vec(args, "invariants");
            let resp = kernel.open_thread(
                args_str(args, "thread_id"),
                args_str(args, "title"),
                invariants,
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_close_thread" => {
            let archive = archive_arg(args, "archive_db_path", workspace);
            let resp = kernel.close_thread(
                args_str(args, "thread_id"),
                args_str(args, "summary"),
                archive.as_deref(),
                args_int(args, "budget", 400),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_recall_thread" => {
            let archive = archive_arg(args, "archive_db_path", workspace);
            let resp = kernel.recall_thread(
                args_str(args, "thread_id"),
                archive.as_deref(),
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_inspect_node" => {
            let archive = archive_arg(args, "archive_db_path", workspace);
            let resp = kernel.inspect_node(
                args_str(args, "node_id"),
                archive.as_deref(),
                args_int(args, "budget", 400),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "verb_compile_context" => {
            let resp = kernel.compile_context(
                args_int(args, "max_tokens", 4096),
                args_int(args, "budget", 400),
            );
            Ok(OpOutcome::Response(resp))
        }
        "verb_list_plugins" => {
            let resp = kernel.list_plugins(args_int(args, "budget", 400));
            Ok(OpOutcome::Response(resp))
        }
        "plugin_manifest" => {
            let value = kernel.plugin_manifest(args_str(args, "plugin"))?;
            Ok(OpOutcome::Value(value))
        }
        "plugin_invoke" => {
            let plugin_args = args.get("args").and_then(Value::as_object);
            let resp = kernel.plugin_invoke(
                args_str(args, "plugin"),
                args_str(args, "verb"),
                plugin_args,
                args_int(args, "budget", 400),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "response_make" => {
            let mut receipts = Vec::new();
            if let Some(items) = args.get("receipts").and_then(Value::as_array) {
                for item in items {
                    receipts.push(CommandReceipt::from_value(item)?);
                }
            }
            let dbs = match args.get("dbs").and_then(Value::as_object) {
                Some(map) => map.clone(),
                None => kernel.dbs(),
            };
            let git_head = match args.get("git_head") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Null) => None,
                Some(_) => None,
                None => kernel.git_head.clone(),
            };
            let payload = args.get("payload").cloned().unwrap_or(Value::Null);
            let budget = args_int(args, "budget", 400);
            let resp = make_response(
                args_str(args, "verb"),
                payload,
                receipts,
                dbs,
                git_head,
                budget,
            );
            Ok(OpOutcome::Response(resp))
        }
        "provenance_create" => {
            let timestamp = args.get("timestamp").cloned().unwrap_or(Value::Null);
            let commands = args.get("commands").cloned().unwrap_or(Value::Null);
            let dbs = args
                .get("dbs")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let git_head = match args.get("git_head") {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            };
            let prov = Provenance::from_raw(&timestamp, &commands, dbs, git_head)?;
            Ok(OpOutcome::Value(Value::Object(prov.to_dict())))
        }
        "receipt_seal" => {
            let receipt_value = args.get("receipt").cloned().unwrap_or(Value::Null);
            let before = CommandReceipt::from_value(&receipt_value)?;
            let prev = args
                .get("prev_sha256")
                .and_then(Value::as_str)
                .unwrap_or("");
            let sealed = before.seal(prev);
            let sealed_dict = sealed.to_dict();
            let recomputed = sealed.recompute_hash(&sealed.prev_sha256);
            let hash_valid = recomputed == sealed.sha256;
            let again = before.seal(prev);
            let deterministic = again.to_dict() == sealed_dict;
            let prev_chain_changes_hash = before.seal("").sha256 != sealed.sha256;
            let mut value = Map::new();
            value.insert("unsealed".to_string(), Value::Object(before.to_dict()));
            value.insert("sealed".to_string(), Value::Object(sealed_dict));
            value.insert("hash_valid".to_string(), Value::Bool(hash_valid));
            value.insert("deterministic".to_string(), Value::Bool(deterministic));
            value.insert(
                "prev_chain_changes_hash".to_string(),
                Value::Bool(prev_chain_changes_hash),
            );
            Ok(OpOutcome::Value(Value::Object(value)))
        }
        "receipt_run" => {
            let argv: Vec<String> = args
                .get("argv")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let raw_cwd = args_opt_str(args, "cwd");
            let cwd = resolve_run_cwd(workspace, raw_cwd.as_deref())?;
            let timeout = args_int(args, "timeout", 30);
            let input_text = args_opt_str(args, "input_text");
            let env_map: Option<HashMap<String, String>> =
                args.get("env").and_then(Value::as_object).map(|map| {
                    map.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                        .collect()
                });
            let env_ref = env_map.as_ref().unwrap_or(session_env);
            let receipt = run_command(&argv, &cwd, timeout, Some(env_ref), input_text.as_deref())?;
            let rdict = receipt.to_dict();
            let hash_sealed = !receipt.sha256.is_empty();
            let hash_valid =
                hash_sealed && receipt.recompute_hash(&receipt.prev_sha256) == receipt.sha256;
            let mut value = Map::new();
            value.insert("receipt".to_string(), Value::Object(rdict));
            value.insert("hash_sealed".to_string(), Value::Bool(hash_sealed));
            value.insert("hash_valid".to_string(), Value::Bool(hash_valid));
            Ok(OpOutcome::Value(Value::Object(value)))
        }
        "ledger_hash_receipt" => {
            let receipt = args.get("receipt").cloned().unwrap_or(Value::Null);
            let hash = ledger::hash_receipt_value(&receipt);
            Ok(OpOutcome::Value(Value::String(hash)))
        }
        "ledger_hash_entry" => {
            let entry = args.get("entry").cloned().unwrap_or(Value::Null);
            let hash = ledger::compute_entry_hash_value(&entry)?;
            Ok(OpOutcome::Value(Value::String(hash)))
        }
        "ledger_append" => {
            let verdict = args_opt_str(args, "verdict");
            let payload = args.get("payload").cloned().unwrap_or(Value::Null);
            let receipts = args
                .get("receipts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let resp = kernel.ledger_append(
                args_str(args, "session_id"),
                args_str(args, "kind"),
                verdict.as_deref(),
                payload,
                &receipts,
                args_int(args, "budget", 400),
            )?;
            Ok(OpOutcome::Response(resp))
        }
        "ledger_verify" => {
            let resp = kernel
                .ledger_verify(args_str(args, "session_id"), args_int(args, "budget", 400))?;
            Ok(OpOutcome::Response(resp))
        }
        other => Err(OpError {
            error_type: "HarnessError".to_string(),
            error_message: format!("unknown operation {other:?}"),
        }),
    })();

    match outcome {
        Ok(OpOutcome::Response(resp)) => response_result(op_id, &op_name, resp),
        Ok(OpOutcome::Value(value)) => value_result(op_id, &op_name, value),
        Err(err) => {
            let mut map = Map::new();
            map.insert("id".to_string(), op_id);
            map.insert("op".to_string(), Value::String(op_name));
            map.insert("status".to_string(), Value::String("error".to_string()));
            map.insert("error_type".to_string(), Value::String(err.error_type));
            map.insert(
                "error_message".to_string(),
                Value::String(err.error_message),
            );
            Value::Object(map)
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

fn sha256_file(path: &Path) -> SResult<String> {
    let bytes =
        fs::read(path).map_err(|e| ScenarioError(format!("read {}: {e}", path.display())))?;
    Ok(sha256_hex(&bytes))
}

fn snapshot_workspace_files(workspace: &Path) -> SResult<Value> {
    let mut out: Vec<(String, Value)> = Vec::new();
    fn walk(dir: &Path, rel_prefix: &str, out: &mut Vec<(String, Value)>) -> SResult<()> {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
            .map_err(|e| ScenarioError(format!("read_dir {}: {e}", dir.display())))?
            .flatten()
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| ScenarioError(format!("file_type {}: {e}", path.display())))?;
            if file_type.is_symlink() {
                let target = fs::read_link(&path)
                    .map_err(|e| ScenarioError(format!("readlink {}: {e}", path.display())))?;
                out.push((rel, {
                    let mut map = Map::new();
                    map.insert(
                        "symlink".to_string(),
                        Value::String(target.to_string_lossy().into_owned()),
                    );
                    Value::Object(map)
                }));
            } else if file_type.is_dir() {
                if rel == ".git" || rel == ".gkh" {
                    continue;
                }
                walk(&path, &rel, out)?;
            } else if file_type.is_file() {
                let meta = entry
                    .metadata()
                    .map_err(|e| ScenarioError(format!("metadata {}: {e}", path.display())))?;
                let mut map = Map::new();
                map.insert("bytes".to_string(), Value::from(meta.len()));
                map.insert("sha256".to_string(), Value::String(sha256_file(&path)?));
                out.push((rel, Value::Object(map)));
            }
        }
        Ok(())
    }
    walk(workspace, "", &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = Map::new();
    for (rel, value) in out {
        result.insert(rel, value);
    }
    Ok(Value::Object(result))
}

fn collect_files_recursive(
    dir: &Path,
    base: &Path,
    files: &mut Vec<(String, PathBuf)>,
) -> SResult<()> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
        .map_err(|e| ScenarioError(format!("read_dir {}: {e}", dir.display())))?
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| ScenarioError(format!("file_type {}: {e}", path.display())))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_files_recursive(&path, base, files)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.push((rel, path));
        }
    }
    Ok(())
}

fn snapshot_sqlite_archives(workspace: &Path) -> SResult<Value> {
    let gkh_dir = workspace.join(".gkh");
    let mut db_files: Vec<(String, PathBuf)> = Vec::new();
    if gkh_dir.is_dir() {
        let mut all = Vec::new();
        collect_files_recursive(&gkh_dir, workspace, &mut all)?;
        for (rel, path) in all {
            if path
                .file_name()
                .map(|n| n.to_string_lossy().ends_with(".db"))
                .unwrap_or(false)
            {
                db_files.push((rel, path));
            }
        }
    }
    db_files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = Map::new();
    for (rel, path) in db_files {
        let conn = Connection::open_read_only(&path)
            .map_err(|e| ScenarioError(format!("cannot open sqlite archive {rel}: {e}")))?;
        let mut tables_out: Vec<Value> = Vec::new();
        for table in ["threads_archive", "thread_nodes_archive"] {
            let exists = {
                let mut stmt = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name=?")
                    .map_err(|e| ScenarioError(format!("cannot read sqlite archive {rel}: {e}")))?;
                stmt.bind_text(1, table)
                    .map_err(|e| ScenarioError(format!("cannot read sqlite archive {rel}: {e}")))?;
                let step = stmt
                    .step()
                    .map_err(|e| ScenarioError(format!("cannot read sqlite archive {rel}: {e}")))?;
                matches!(step, Step::Row)
            };
            if !exists {
                continue;
            }
            let pragma = format!("PRAGMA table_info({table})");
            let mut columns: Vec<Value> = Vec::new();
            {
                let mut stmt = conn
                    .prepare(&pragma)
                    .map_err(|e| ScenarioError(format!("cannot read sqlite archive {rel}: {e}")))?;
                loop {
                    let step = stmt.step().map_err(|e| {
                        ScenarioError(format!("cannot read sqlite archive {rel}: {e}"))
                    })?;
                    match step {
                        Step::Row => {
                            if let Some(name) = stmt.column_text(1) {
                                columns.push(Value::String(name));
                            }
                        }
                        Step::Done => break,
                    }
                }
            }
            let query = if table == "threads_archive" {
                "SELECT thread_id,session_id,title,status,summary,invariants,node_ids,created_at,closed_at FROM threads_archive ORDER BY thread_id"
            } else {
                "SELECT node_id,thread_id,kind,label,payload,created_at FROM thread_nodes_archive ORDER BY rowid"
            };
            let mut rows: Vec<Value> = Vec::new();
            {
                let mut stmt = conn
                    .prepare(query)
                    .map_err(|e| ScenarioError(format!("cannot read sqlite archive {rel}: {e}")))?;
                loop {
                    let step = stmt.step().map_err(|e| {
                        ScenarioError(format!("cannot read sqlite archive {rel}: {e}"))
                    })?;
                    match step {
                        Step::Row => {
                            let count = stmt.column_count();
                            let mut row: Vec<Value> = Vec::new();
                            for idx in 0..count {
                                match stmt.column_text(idx) {
                                    Some(text) => row.push(Value::String(text)),
                                    None => row.push(Value::Null),
                                }
                            }
                            rows.push(Value::Array(row));
                        }
                        Step::Done => break,
                    }
                }
            }
            let mut table_map = Map::new();
            table_map.insert("name".to_string(), Value::String(table.to_string()));
            table_map.insert("columns".to_string(), Value::Array(columns));
            table_map.insert("rows".to_string(), Value::Array(rows));
            tables_out.push(Value::Object(table_map));
        }
        let mut archive_map = Map::new();
        archive_map.insert("tables".to_string(), Value::Array(tables_out));
        result.insert(rel, Value::Object(archive_map));
    }
    Ok(Value::Object(result))
}

fn snapshot_ledger_artifacts(workspace: &Path) -> SResult<Value> {
    let ledger_dir = workspace.join(".gkh").join("ledger");
    if !ledger_dir.is_dir() {
        return Ok(Value::Object(Map::new()));
    }
    let mut files = Vec::new();
    collect_files_recursive(&ledger_dir, &ledger_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = Map::new();
    for (rel, path) in files {
        let bytes =
            fs::read(&path).map_err(|e| ScenarioError(format!("read {}: {e}", path.display())))?;
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        let value = if rel.ends_with(".jsonl") {
            let mut lines_out = Vec::new();
            for line in py_splitlines(&raw, false) {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(parsed) => lines_out.push(parsed),
                    Err(_) => {
                        let mut map = Map::new();
                        map.insert("__unparseable__".to_string(), Value::String(line));
                        lines_out.push(Value::Object(map));
                    }
                }
            }
            Value::Array(lines_out)
        } else if rel.ends_with(".json") {
            match serde_json::from_str::<Value>(&raw) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let mut map = Map::new();
                    map.insert("__unparseable__".to_string(), Value::String(raw));
                    Value::Object(map)
                }
            }
        } else {
            let mut map = Map::new();
            map.insert("__unparseable__".to_string(), Value::String(raw));
            Value::Object(map)
        };
        result.insert(rel, value);
    }
    Ok(Value::Object(result))
}

fn snapshot_home_files(home: &Path) -> SResult<Value> {
    let mut out: Vec<(String, Value)> = Vec::new();
    if home.is_dir() {
        let mut files = Vec::new();
        collect_files_recursive(home, home, &mut files)?;
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel, path) in files {
            let data = fs::read(&path)
                .map_err(|e| ScenarioError(format!("read {}: {e}", path.display())))?;
            let text = if data.len() <= 65536 {
                match std::str::from_utf8(&data) {
                    Ok(s) => Value::String(s.to_string()),
                    Err(_) => Value::Null,
                }
            } else {
                Value::Null
            };
            let mut map = Map::new();
            map.insert("bytes".to_string(), Value::from(data.len()));
            map.insert("sha256".to_string(), Value::String(sha256_hex(&data)));
            map.insert("text".to_string(), text);
            out.push((rel, Value::Object(map)));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = Map::new();
    for (rel, value) in out {
        result.insert(rel, value);
    }
    Ok(Value::Object(result))
}

fn snapshot_temp_files(tmp_root: &Path, excluded_top: &[String]) -> SResult<Value> {
    let mut out: Vec<(String, Value)> = Vec::new();
    fn walk(
        dir: &Path,
        rel_prefix: &str,
        top_level: bool,
        excluded_top: &[String],
        out: &mut Vec<(String, Value)>,
    ) -> SResult<()> {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
            .map_err(|e| ScenarioError(format!("read_dir {}: {e}", dir.display())))?
            .flatten()
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if top_level && excluded_top.contains(&name) {
                continue;
            }
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| ScenarioError(format!("file_type {}: {e}", path.display())))?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                walk(&path, &rel, false, excluded_top, out)?;
            } else if file_type.is_file() {
                let meta = entry
                    .metadata()
                    .map_err(|e| ScenarioError(format!("metadata {}: {e}", path.display())))?;
                let mut map = Map::new();
                map.insert("bytes".to_string(), Value::from(meta.len()));
                map.insert("sha256".to_string(), Value::String(sha256_file(&path)?));
                out.push((rel, Value::Object(map)));
            }
        }
        Ok(())
    }
    walk(tmp_root, "", true, excluded_top, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = Map::new();
    for (rel, value) in out {
        result.insert(rel, value);
    }
    Ok(Value::Object(result))
}

fn snapshot_git_head(workspace: &str, session_env: &HashMap<String, String>) -> Option<String> {
    let argv = vec![
        "git".to_string(),
        "rev-parse".to_string(),
        "HEAD".to_string(),
    ];
    match run_command(&argv, workspace, 10, Some(session_env), None) {
        Ok(receipt) if receipt.returncode == 0 => Some(receipt.stdout.trim().to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

struct TempRootGuard {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct CwdGuard {
    original: Option<PathBuf>,
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.original {
            let _ = std::env::set_current_dir(path);
        }
    }
}

fn random_suffix(seed: u128, attempt: u32) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    let mut state = seed ^ ((attempt as u128) << 64) ^ 0x9e37_79b9_7f4a_7c15u128;
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let idx = (state % (ALPHABET.len() as u128)) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn create_temp_root() -> SResult<PathBuf> {
    let base = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let seed = nanos ^ ((pid as u128) << 32);
    for attempt in 0..1000u32 {
        let suffix = random_suffix(seed, attempt);
        let candidate = base.join(format!("gkh-phase2-{suffix}"));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                let canon = fs::canonicalize(&candidate).map_err(|e| {
                    ScenarioError(format!(
                        "canonicalize temp root {}: {e}",
                        candidate.display()
                    ))
                })?;
                return Ok(canon);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(ScenarioError(format!(
                    "create temp root {}: {err}",
                    candidate.display()
                )))
            }
        }
    }
    Err(ScenarioError(
        "could not create unique temp root".to_string(),
    ))
}

/// Execute a validated scenario value and return the raw `gkh-result/1.0`
/// JSON value.
pub fn run_scenario(scenario: &Value) -> SResult<Value> {
    validate_scenario(scenario)
        .map_err(|err| ScenarioError(format!("scenario schema validation failed: {err}")))?;
    let session_cfg = scenario
        .get("session")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let workspace_name = session_cfg
        .get("workspace_name")
        .and_then(Value::as_str)
        .unwrap_or("ws")
        .to_string();
    let session_id = session_cfg
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{workspace_name}-session"));
    let atheneum_db_rel = session_cfg
        .get("atheneum_db_rel")
        .and_then(Value::as_str)
        .unwrap_or("missing_atheneum.db")
        .to_string();

    let keep_tmp = std::env::var("GKH_PARITY_KEEP_TMP")
        .map(|v| v == "1")
        .unwrap_or(false);
    let tmp_root = create_temp_root()?;
    let _tmp_guard = TempRootGuard {
        path: tmp_root.clone(),
        keep: keep_tmp,
    };
    let workspace = tmp_root.join(&workspace_name);
    for dir in [
        tmp_root.join("home"),
        tmp_root.join("tmp"),
        tmp_root.join("bin"),
        workspace.clone(),
    ] {
        fs::create_dir_all(&dir)
            .map_err(|e| ScenarioError(format!("create dir {}: {e}", dir.display())))?;
    }
    let workspace = fs::canonicalize(&workspace)
        .map_err(|e| ScenarioError(format!("canonicalize workspace: {e}")))?;
    let workspace_str = workspace.to_string_lossy().into_owned();
    let atheneum_db_path = tmp_root.join(&atheneum_db_rel);
    let session_env = build_session_env(&tmp_root.to_string_lossy(), &session_id);

    setup_fixture(scenario, &tmp_root, &workspace, &session_env)?;

    let cwd_guard = CwdGuard {
        original: std::env::current_dir().ok(),
    };
    std::env::set_current_dir(&workspace)
        .map_err(|e| ScenarioError(format!("chdir workspace: {e}")))?;

    let mut kernel = Kernel::new(
        workspace_str.clone(),
        atheneum_db_path,
        session_id,
        session_env.clone(),
    );

    let operations = scenario
        .get("operations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let inner: SResult<Value> = (|| {
        let mut op_results: Vec<Value> = Vec::with_capacity(operations.len());
        let mut thread_generations: HashMap<String, u64> = HashMap::new();
        // Python thread projections share the live `node_ids` list object with
        // the graph thread; later adds to the same thread mutate the earlier
        // operation result. Track projection aliases/generations to reproduce
        // that observable aliasing exactly.
        let mut thread_aliases: Vec<(usize, String, u64)> = Vec::new();
        for (op_index, op) in operations.iter().enumerate() {
            let op_name = op.get("op").and_then(Value::as_str).unwrap_or("");
            let op_args = op.get("args").and_then(Value::as_object);
            let recalled_existed = if op_name == "context_recall_thread" {
                op_args
                    .and_then(|a| a.get("thread_id"))
                    .and_then(Value::as_str)
                    .map(|tid| kernel.context_graph.threads.contains_key(tid))
                    .unwrap_or(false)
            } else {
                false
            };
            let value = dispatch_op(&mut kernel, &workspace_str, &session_env, op);
            let ok = value.get("status").and_then(Value::as_str) == Some("ok");
            op_results.push(value);
            if ok {
                let alias_tid: Option<String> = match op_name {
                    "context_open_thread" => {
                        let tid = op_args
                            .and_then(|a| a.get("thread_id"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(tid) = &tid {
                            *thread_generations.entry(tid.clone()).or_insert(0) += 1;
                        }
                        tid
                    }
                    "context_merge_subthread" => {
                        let tid = op_args
                            .and_then(|a| a.get("subthread"))
                            .and_then(Value::as_object)
                            .and_then(|s| s.get("thread_id"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(tid) = &tid {
                            *thread_generations.entry(tid.clone()).or_insert(0) += 1;
                        }
                        tid
                    }
                    "context_recall_thread" => {
                        let tid = op_args
                            .and_then(|a| a.get("thread_id"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(tid) = &tid {
                            if !recalled_existed {
                                *thread_generations.entry(tid.clone()).or_insert(0) += 1;
                            }
                        }
                        tid
                    }
                    _ => None,
                };
                if let Some(tid) = alias_tid {
                    let gen = thread_generations.get(&tid).copied().unwrap_or(0);
                    thread_aliases.push((op_index, tid, gen));
                }
            }
            for (idx, tid, gen) in &thread_aliases {
                if thread_generations.get(tid).copied().unwrap_or(0) != *gen {
                    continue;
                }
                if let Some(thread) = kernel.context_graph.threads.get(tid) {
                    if let Some(value_obj) = op_results.get_mut(*idx).and_then(Value::as_object_mut)
                    {
                        if let Some(Value::Object(vmap)) = value_obj.get_mut("value") {
                            vmap.insert(
                                "node_ids".to_string(),
                                Value::Array(
                                    thread.node_ids.iter().cloned().map(Value::String).collect(),
                                ),
                            );
                        }
                    }
                }
            }
        }
        let snapshot = {
            let mut snap = Map::new();
            snap.insert(
                "workspace_files".to_string(),
                snapshot_workspace_files(&workspace)?,
            );
            snap.insert(
                "sqlite_archives".to_string(),
                snapshot_sqlite_archives(&workspace)?,
            );
            snap.insert(
                "ledger_artifacts".to_string(),
                snapshot_ledger_artifacts(&workspace)?,
            );
            snap.insert(
                "home_files".to_string(),
                snapshot_home_files(&tmp_root.join("home"))?,
            );
            let excluded = vec![
                workspace_name.clone(),
                "home".to_string(),
                "tmp".to_string(),
                "bin".to_string(),
            ];
            snap.insert(
                "temp_files".to_string(),
                snapshot_temp_files(&tmp_root, &excluded)?,
            );
            snap.insert(
                "workspace_git_head".to_string(),
                snapshot_git_head(&workspace_str, &session_env)
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            Value::Object(snap)
        };

        let mut session = Map::new();
        session.insert(
            "workspace_name".to_string(),
            Value::String(workspace_name.clone()),
        );
        session.insert("project".to_string(), Value::String(kernel.project.clone()));
        session.insert(
            "session_id".to_string(),
            Value::String(kernel.session_id.clone()),
        );
        session.insert("cwd".to_string(), Value::String(kernel.cwd.clone()));
        session.insert(
            "atheneum_db".to_string(),
            Value::String(kernel.atheneum_db.to_string_lossy().into_owned()),
        );
        session.insert(
            "git_head".to_string(),
            kernel
                .git_head
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );

        let mut result = Map::new();
        result.insert(
            "schema_version".to_string(),
            Value::String("gkh-result/1.0".to_string()),
        );
        result.insert(
            "scenario_id".to_string(),
            Value::String(
                scenario
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        result.insert("session".to_string(), Value::Object(session));
        result.insert("operations".to_string(), Value::Array(op_results));
        result.insert("snapshot".to_string(), snapshot);
        Ok(Value::Object(result))
    })();

    kernel.shutdown();
    drop(cwd_guard);
    inner
}

/// Read a scenario file and execute it.
pub fn run_scenario_file(path: &Path) -> SResult<Value> {
    let raw = fs::read_to_string(path)
        .map_err(|e| ScenarioError(format!("cannot read scenario {}: {e}", path.display())))?;
    let scenario: Value = serde_json::from_str(&raw)
        .map_err(|e| ScenarioError(format!("cannot parse scenario {}: {e}", path.display())))?;
    if !scenario.is_object() {
        return Err(ScenarioError(
            "scenario JSON root must be an object".to_string(),
        ));
    }
    run_scenario(&scenario)
}

/// Serialize a raw result as canonical ASCII pretty JSON with trailing newline
/// (matches `json.dumps(result, ensure_ascii=True, indent=2) + "\n"`).
pub fn result_to_text(result: &Value) -> String {
    let mut text = pretty_json(result);
    text.push('\n');
    text
}
