//! Phase 2 kernel session and in-scope verb implementations.
//!
//! Direct port of the in-scope `Kernel` methods in `grounded_kernel/kernel.py`
//! (`status`, `read`, `write`, `patch`, `edit`, `exec`, `search`,
//! `audit_deliverables`, thread/context wrappers, plugin wrappers, ledger
//! wrappers) with the exact payload key order, receipts, and error strings
//! pinned in `PARITY_CONTRACT.md` §5.5.

use crate::bridge::SessionContext;
use crate::context_graph::ContextGraph;
use crate::error::{KernelError, Result};
use crate::json::{now_utc_isoformat, python_repr};
use crate::ledger::LedgerHost;
use crate::plugins::PluginManager;
use crate::receipts::{run_command, CommandReceipt};
use crate::responses::{make_response, Response};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Exact ordered `list(VERBS.keys())` from the Python oracle (65 names).
pub const VERB_NAMES: [&str; 65] = [
    "read",
    "edit",
    "write",
    "patch",
    "exec",
    "build_tool",
    "status",
    "context",
    "investigate",
    "search",
    "impact",
    "navigate",
    "serve",
    "guided_serve",
    "math",
    "review_changes",
    "verify",
    "recall",
    "recall_lineage",
    "mistakes",
    "recall_tasks",
    "recall_wiki",
    "recall_recent",
    "recall_fact",
    "rerun",
    "audit_deliverables",
    "audit_security",
    "audit_wiring",
    "ledger_append",
    "ledger_verify",
    "learn_skill",
    "verify_skill",
    "list_skills",
    "get_skill",
    "run_skill",
    "audit_pair",
    "map_repo",
    "adversarial_review",
    "record_review",
    "record_cheat",
    "digest_failures",
    "propose_edits",
    "recall_rules",
    "rule_outcome",
    "settle_interventions",
    "spawn",
    "open_thread",
    "close_thread",
    "recall_thread",
    "inspect_node",
    "compile_context",
    "list_plugins",
    "register_plugin",
    "register_plugin_code",
    "load_persisted_plugins",
    "evolve_skill",
    "evolve_plugin",
    "compose_plugin",
    "dream",
    "scaffold",
    "git_status",
    "git_diff",
    "git_log",
    "git_commit",
    "ci",
];

/// Python `str.splitlines()` semantics. Supports `\n`, `\r`, `\r\n`, `\v`,
/// `\f`, `\x1c`, `\x1d`, `\x1e`, `\x85`, U+2028, and U+2029.
pub fn py_splitlines(text: &str, keepends: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let is_break = matches!(
            ch,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !is_break {
            current.push(ch);
            continue;
        }
        if ch == '\r' && chars.peek() == Some(&'\n') {
            chars.next();
            if keepends {
                current.push_str("\r\n");
            }
            lines.push(std::mem::take(&mut current));
        } else {
            if keepends {
                current.push(ch);
            }
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Python `Path.resolve(strict=False)`-compatible resolution: follows
/// existing symlinks (even to missing targets) and collapses `..` after
/// resolving the preceding prefix.
pub fn resolve_path_strict_false(path: &Path) -> PathBuf {
    let mut result = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let mut queue: VecDeque<String> = VecDeque::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                result = PathBuf::from("/");
                queue.clear();
            }
            Component::Prefix(_) => {}
            Component::CurDir => {}
            Component::ParentDir => queue.push_back("..".to_string()),
            Component::Normal(part) => queue.push_back(part.to_string_lossy().into_owned()),
        }
    }
    let mut hops = 0usize;
    while let Some(part) = queue.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            result.pop();
            continue;
        }
        result.push(&part);
        let is_symlink = fs::symlink_metadata(&result)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink && hops < 40 {
            if let Ok(target) = fs::read_link(&result) {
                hops += 1;
                result.pop();
                let mut front: VecDeque<String> = VecDeque::new();
                if target.is_absolute() {
                    result = PathBuf::from("/");
                }
                for comp in target.components() {
                    match comp {
                        Component::RootDir => {
                            result = PathBuf::from("/");
                        }
                        Component::Prefix(_) => {}
                        Component::CurDir => {}
                        Component::ParentDir => front.push_back("..".to_string()),
                        Component::Normal(part) => {
                            front.push_back(part.to_string_lossy().into_owned())
                        }
                    }
                }
                front.append(&mut queue);
                queue = front;
            }
        }
    }
    result
}

/// Python `_tail(text, limit=2000)`: returns (text, cut).
pub fn tail_text(text: &str, limit: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= limit {
        return (text.to_string(), false);
    }
    let elided = count - limit;
    let tail: String = text.chars().skip(elided).collect();
    (format!("[...{elided} chars elided...]\n{tail}"), true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HotKey {
    path: String,
    start: i64,
    end: Option<i64>,
}

impl HotKey {
    fn matches_invalidate(&self, raw_path: &str, target_name: &str) -> bool {
        self.path == raw_path || self.path == target_name
    }
}

/// OrderedDict(maxsize=8) equivalent for read hot-cache payloads.
#[derive(Debug, Default)]
struct HotCache {
    entries: Vec<(HotKey, Map<String, Value>)>,
}

impl HotCache {
    fn get_mut(&mut self, key: &HotKey) -> Option<&mut Map<String, Value>> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        if pos + 1 != self.entries.len() {
            let entry = self.entries.remove(pos);
            self.entries.push(entry);
        }
        self.entries.last_mut().map(|(_, payload)| payload)
    }

    fn insert(&mut self, key: HotKey, payload: Map<String, Value>, max: usize) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        self.entries.push((key, payload));
        while self.entries.len() > max {
            self.entries.remove(0);
        }
    }

    fn invalidate(&mut self, raw_path: &str, target_name: &str) {
        self.entries
            .retain(|(key, _)| !key.matches_invalidate(raw_path, target_name));
    }
}

/// In-process read cache entry (`_read_cache`).
#[derive(Clone, Debug)]
pub struct ReadCacheEntry {
    pub start: i64,
    pub end: i64,
    pub raw: String,
}

/// Phase 2 kernel session.
pub struct Kernel {
    pub db: Option<PathBuf>,
    pub project: String,
    pub cwd: String,
    pub atheneum_db: PathBuf,
    pub timeout: i64,
    pub gate_timeout: i64,
    pub session_id: String,
    pub git_head: Option<String>,
    pub context_graph: ContextGraph,
    pub plugins: PluginManager,
    pub env: HashMap<String, String>,
    pub read_counts: HashMap<String, i64>,
    pub search_counts: HashMap<String, i64>,
    pub read_first_turn: HashMap<String, i64>,
    pub read_cache: HashMap<String, ReadCacheEntry>,
    hot_cache: HotCache,
    max_hot_cache_entries: usize,
}

impl Kernel {
    /// Construct a kernel session for an isolated workspace with the supplied
    /// session environment. `db` is always `None` for the standalone Phase 2
    /// session; `timeout = 60`, `gate_timeout = 900`.
    pub fn new(
        cwd: impl Into<String>,
        atheneum_db: impl Into<PathBuf>,
        session_id: impl Into<String>,
        env: HashMap<String, String>,
    ) -> Self {
        Self::with_timeouts(cwd, atheneum_db, session_id, env, 60, 900)
    }

    /// Construct with explicit command/gate timeouts (tests and embedding).
    pub fn with_timeouts(
        cwd: impl Into<String>,
        atheneum_db: impl Into<PathBuf>,
        session_id: impl Into<String>,
        env: HashMap<String, String>,
        timeout: i64,
        gate_timeout: i64,
    ) -> Self {
        let cwd = cwd.into();
        let project = Path::new(&cwd)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let atheneum_db = atheneum_db.into();
        let session_id = session_id.into();
        let git_head = match run_command(
            &[
                "git".to_string(),
                "rev-parse".to_string(),
                "HEAD".to_string(),
            ],
            &cwd,
            10,
            Some(&env),
            None,
        ) {
            Ok(receipt) if receipt.returncode == 0 => Some(receipt.stdout.trim().to_string()),
            _ => None,
        };
        let session = SessionContext::new(
            cwd.clone(),
            atheneum_db.to_string_lossy().into_owned(),
            git_head.clone(),
            session_id.clone(),
            project.clone(),
        );
        let plugins = PluginManager::new(session, env.clone());
        let context_graph = ContextGraph::new(session_id.clone());
        Self {
            db: None,
            project,
            cwd,
            atheneum_db,
            timeout,
            gate_timeout,
            session_id,
            git_head,
            context_graph,
            plugins,
            env,
            read_counts: HashMap::new(),
            search_counts: HashMap::new(),
            read_first_turn: HashMap::new(),
            read_cache: HashMap::new(),
            hot_cache: HotCache::default(),
            max_hot_cache_entries: 8,
        }
    }

    pub fn dbs(&self) -> Map<String, Value> {
        let mut dbs = Map::new();
        dbs.insert(
            "atheneum".to_string(),
            Value::String(self.atheneum_db.to_string_lossy().into_owned()),
        );
        if let Some(db) = &self.db {
            dbs.insert(
                "magellan".to_string(),
                Value::String(db.to_string_lossy().into_owned()),
            );
        }
        dbs
    }

    /// Kernel `_run(argv, receipts, cwd=None, timeout=None, env=None)`.
    pub fn run_argv(
        &mut self,
        argv: &[String],
        receipts: &mut Vec<CommandReceipt>,
        cwd: Option<&str>,
        timeout: Option<i64>,
        env: Option<&HashMap<String, String>>,
    ) -> Result<CommandReceipt> {
        let cwd_str = cwd.unwrap_or(&self.cwd);
        let timeout_val = timeout.unwrap_or(self.timeout);
        let env_ref = env.unwrap_or(&self.env);
        let receipt = run_command(argv, cwd_str, timeout_val, Some(env_ref), None)?;
        receipts.push(receipt.clone());
        Ok(receipt)
    }

    fn respond(
        &self,
        verb: &str,
        payload: Value,
        receipts: Vec<CommandReceipt>,
        budget: i64,
    ) -> Response {
        make_response(
            verb,
            payload,
            receipts,
            self.dbs(),
            self.git_head.clone(),
            budget,
        )
    }

    pub fn archive_db(&self, override_path: Option<&str>) -> String {
        match override_path {
            Some(path) if !path.is_empty() => path.to_string(),
            _ => Path::new(&self.cwd)
                .join(".gkh")
                .join("archive.db")
                .to_string_lossy()
                .into_owned(),
        }
    }

    // -- verbs -------------------------------------------------------------

    pub fn status(&self, budget: i64) -> Response {
        let mut payload = Map::new();
        payload.insert("project".to_string(), Value::String(self.project.clone()));
        payload.insert("cwd".to_string(), Value::String(self.cwd.clone()));
        payload.insert(
            "git_head".to_string(),
            self.git_head
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        payload.insert(
            "database".to_string(),
            self.db
                .as_ref()
                .map(|db| Value::String(db.to_string_lossy().into_owned()))
                .unwrap_or(Value::Null),
        );
        payload.insert(
            "atheneum_database".to_string(),
            Value::String(self.atheneum_db.to_string_lossy().into_owned()),
        );
        payload.insert(
            "verbs_available".to_string(),
            Value::Array(
                VERB_NAMES
                    .iter()
                    .map(|name| Value::String((*name).to_string()))
                    .collect(),
            ),
        );
        payload.insert("plugins".to_string(), Value::Object(self.plugins.listing()));
        self.respond("status", Value::Object(payload), Vec::new(), budget)
    }

    pub fn read(
        &mut self,
        path: &str,
        start: Option<i64>,
        end: Option<i64>,
        start_line: Option<i64>,
        end_line: Option<i64>,
        budget: i64,
    ) -> Result<Response> {
        if start_line.is_some() && start.is_some() {
            return Err(KernelError::Type(
                "k.read() got both 'start' and 'start_line' \u{2014} pass only one".to_string(),
            ));
        }
        if end_line.is_some() && end.is_some() {
            return Err(KernelError::Type(
                "k.read() got both 'end' and 'end_line' \u{2014} pass only one".to_string(),
            ));
        }
        let start = start_line.or(start).unwrap_or(1);
        let end = end_line.or(end);
        let s = start.max(1);
        let norm_key = path.to_string();
        let path_obj = Path::new(path);
        let target = if path_obj.is_absolute() {
            path_obj.to_path_buf()
        } else {
            Path::new(&self.cwd).join(path)
        };
        let spec_exempt = path_obj
            .components()
            .any(|comp| matches!(comp, Component::Normal(part) if part == "conductor"))
            || matches!(
                path_obj.file_name().and_then(|n| n.to_str()),
                Some("spec.md") | Some("plan.md")
            );
        let bucket_start = s.div_euclid(50) * 50;
        let end_for_bucket = match end {
            Some(v) if v != 0 => v,
            _ => 1000,
        };
        let bucket_end = ((end_for_bucket + 49).div_euclid(50)) * 50;
        let span_bucket = format!("{norm_key}:{bucket_start}-{bucket_end}");
        let count = self.read_counts.entry(span_bucket.clone()).or_insert(0);
        *count += 1;
        let count = *count;

        if !spec_exempt && count >= 3 {
            let first_t = *self.read_first_turn.get(&span_bucket).unwrap_or(&1);
            let excerpt = match fs::read(&target) {
                Ok(bytes) => String::from_utf8_lossy(&bytes)
                    .chars()
                    .take(400)
                    .collect::<String>(),
                Err(_) => String::new(),
            };
            let end_disp = end
                .map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string());
            let mut payload = Map::new();
            payload.insert("available".to_string(), Value::Bool(false));
            payload.insert(
                "reason".to_string(),
                Value::String(format!(
                    "already read {count} times this generation \u{2014} use the content you have (turn {first_t})"
                )),
            );
            payload.insert("refusal".to_string(), Value::Bool(true));
            payload.insert(
                "warning".to_string(),
                Value::String("HARNESS_READ_SATURATION_LIMIT".to_string()),
            );
            payload.insert("path".to_string(), Value::String(norm_key.clone()));
            payload.insert(
                "lines".to_string(),
                Value::Array(vec![
                    Value::from(s),
                    end.map(Value::from).unwrap_or(Value::Null),
                ]),
            );
            payload.insert("read_count".to_string(), Value::from(count));
            payload.insert("first_read_turn".to_string(), Value::from(first_t));
            payload.insert("excerpt_head".to_string(), Value::String(excerpt));
            payload.insert(
                "guidance".to_string(),
                Value::String(format!(
                    "You have inspected {norm_key} lines {s}-{end_disp} {count} times. Construct and apply your fix directly with k.patch('{norm_key}', target=..., replacement=...)."
                )),
            );
            return Ok(self.respond("read", Value::Object(payload), Vec::new(), budget));
        }

        self.read_first_turn.entry(span_bucket.clone()).or_insert(1);

        let cache_key = HotKey {
            path: norm_key.clone(),
            start: s,
            end,
        };
        if let Some(cached) = self.hot_cache.get_mut(&cache_key) {
            let mut cached_payload = cached.clone();
            cached_payload.insert("cached".to_string(), Value::Bool(true));
            cached_payload.insert("available".to_string(), Value::Bool(true));
            cached_payload.insert("refusal".to_string(), Value::Bool(false));
            return Ok(self.respond("read", Value::Object(cached_payload), Vec::new(), budget));
        }

        if !target.is_file() {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("found".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("file not found: {path}")),
            );
            return Ok(self.respond("read", Value::Object(payload), Vec::new(), budget));
        }

        let bytes = match fs::read(&target) {
            Ok(bytes) => bytes,
            Err(err) => {
                let mut payload = Map::new();
                payload.insert("path".to_string(), Value::String(path.to_string()));
                payload.insert("found".to_string(), Value::Bool(false));
                payload.insert(
                    "error".to_string(),
                    Value::String(format!("cannot read {path}: {err}")),
                );
                return Ok(self.respond("read", Value::Object(payload), Vec::new(), budget));
            }
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let lines = py_splitlines(&text, false);
        let total_lines = lines.len() as i64;
        let s = start.max(1);
        let e = match end {
            Some(v) => v.min(total_lines),
            None => total_lines,
        };
        let cache_key = HotKey {
            path: norm_key.clone(),
            start: s,
            end: Some(e),
        };
        if let Some(cached) = self.hot_cache.get_mut(&cache_key) {
            let mut cached_payload = cached.clone();
            cached_payload.insert("cached".to_string(), Value::Bool(true));
            cached_payload.insert("available".to_string(), Value::Bool(true));
            cached_payload.insert("refusal".to_string(), Value::Bool(false));
            return Ok(self.respond("read", Value::Object(cached_payload), Vec::new(), budget));
        }

        let start_idx = (s - 1).max(0) as usize;
        let stop_idx = if e < 0 {
            let candidate = total_lines + e;
            candidate.max(0) as usize
        } else {
            e.max(0) as usize
        };
        let selected: Vec<&String> = if start_idx >= lines.len() || stop_idx <= start_idx {
            Vec::new()
        } else {
            lines[start_idx..stop_idx.min(lines.len())].iter().collect()
        };
        let content_numbered = selected
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{}: {line}", i as i64 + s))
            .collect::<Vec<_>>()
            .join("\n");
        let raw_text = selected
            .iter()
            .map(|line| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.read_cache.insert(
            span_bucket,
            ReadCacheEntry {
                start: s,
                end: e,
                raw: raw_text,
            },
        );

        let receipt = CommandReceipt::new(
            vec![
                "read".to_string(),
                path.to_string(),
                format!("--lines={s}-{e}"),
            ],
            self.cwd.clone(),
            0,
            format!("read {} lines ({s}-{e}) from {path}", selected.len()),
            String::new(),
            now_utc_isoformat(),
            1,
        );
        let receipts = vec![receipt];

        let mut payload = Map::new();
        payload.insert("path".to_string(), Value::String(path.to_string()));
        payload.insert("found".to_string(), Value::Bool(true));
        payload.insert("available".to_string(), Value::Bool(true));
        payload.insert("refusal".to_string(), Value::Bool(false));
        payload.insert("start_line".to_string(), Value::from(s));
        payload.insert("end_line".to_string(), Value::from(e));
        payload.insert("total_lines".to_string(), Value::from(total_lines));
        payload.insert("content".to_string(), Value::String(content_numbered));
        self.hot_cache
            .insert(cache_key, payload.clone(), self.max_hot_cache_entries);
        Ok(self.respond("read", Value::Object(payload), receipts, budget))
    }

    fn resolve_write_target(&self, path: &str) -> Option<PathBuf> {
        let raw = Path::new(path);
        let target = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            Path::new(&self.cwd).join(raw)
        };
        let workspace_root = resolve_path_strict_false(Path::new(&self.cwd));
        let resolved = resolve_path_strict_false(&target);
        if resolved == workspace_root || resolved.starts_with(&workspace_root) {
            Some(target)
        } else {
            None
        }
    }

    fn reset_read_state(&mut self, raw_path: &str, target: &Path) {
        let target_name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for (key, count) in self.read_counts.iter_mut() {
            if key.starts_with(raw_path) || key.starts_with(&target_name) {
                *count = 0;
            }
        }
        self.hot_cache.invalidate(raw_path, &target_name);
    }

    pub fn write(&mut self, path: &str, content: &str, overwrite: bool, budget: i64) -> Response {
        let target = self.resolve_write_target(path);
        let Some(target) = target else {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("written".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!(
                    "refused: '{path}' resolves outside the workspace ({}). write() only creates/modifies files inside the current workspace.",
                    self.cwd
                )),
            );
            return self.respond("write", Value::Object(payload), Vec::new(), budget);
        };
        if target.exists() && !overwrite {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("written".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("file exists and overwrite=False: {path}")),
            );
            return self.respond("write", Value::Object(payload), Vec::new(), budget);
        }
        let write_result = (|| -> std::io::Result<()> {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, content.as_bytes())
        })();
        if let Err(err) = write_result {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("written".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("cannot write {path}: {err}")),
            );
            return self.respond("write", Value::Object(payload), Vec::new(), budget);
        }
        let target_name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.hot_cache.invalidate(path, &target_name);

        let num_lines = py_splitlines(content, false).len() as i64;
        let num_bytes = content.len() as i64;
        let receipt = CommandReceipt::new(
            vec![
                "write".to_string(),
                path.to_string(),
                format!("--bytes={num_bytes}"),
                format!("--lines={num_lines}"),
            ],
            self.cwd.clone(),
            0,
            format!("wrote {num_bytes} bytes ({num_lines} lines) to {path}"),
            String::new(),
            now_utc_isoformat(),
            1,
        );
        self.reset_read_state(path, &target);

        let mut payload = Map::new();
        payload.insert("path".to_string(), Value::String(path.to_string()));
        payload.insert("written".to_string(), Value::Bool(true));
        payload.insert("bytes".to_string(), Value::from(num_bytes));
        payload.insert("lines".to_string(), Value::from(num_lines));
        self.respond("write", Value::Object(payload), vec![receipt], budget)
    }

    pub fn patch(&mut self, path: &str, target: &str, replacement: &str, budget: i64) -> Response {
        let placeholders = [
            "path",
            "file",
            "file_path",
            "target",
            "filename",
            "<path>",
            "<file>",
        ];
        let path_key = path.trim().to_lowercase();
        if placeholders.contains(&path_key.as_str()) {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!(
                    "[HARNESS INTERVENTION] '{path}' is a placeholder variable name. Please substitute the real file path you intend to edit (e.g. 'src/module.py')."
                )),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        }
        if target.trim().is_empty() {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(
                    "refused: target is empty. patch() replaces an exact, non-empty substring - it cannot mean 'prepend' or 'append'. To add content at the top of a file, k.read() it first and use its first real line as the target with your addition included in replacement, or use k.write() to rewrite the whole file."
                        .to_string(),
                ),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        }
        let Some(file_path) = self.resolve_write_target(path) else {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!(
                    "refused: '{path}' resolves outside the workspace ({}). patch() only modifies files inside the current workspace.",
                    self.cwd
                )),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        };
        if !file_path.is_file() {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("file not found: {path}")),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        }
        let bytes = match fs::read(&file_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let mut payload = Map::new();
                payload.insert("path".to_string(), Value::String(path.to_string()));
                payload.insert("patched".to_string(), Value::Bool(false));
                payload.insert(
                    "error".to_string(),
                    Value::String(format!("cannot read {path}: {err}")),
                );
                return self.respond("patch", Value::Object(payload), Vec::new(), budget);
            }
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if !text.contains(target) {
            let target_stripped_lines: Vec<String> = py_splitlines(target, false)
                .iter()
                .map(|line| line.trim().to_string())
                .filter(|line| !line.is_empty())
                .collect();
            let mut found_span: Option<String> = None;
            if let Some(first_line) = target_stripped_lines.first() {
                for (idx, line) in py_splitlines(&text, false).iter().enumerate() {
                    if line.contains(first_line.as_str()) {
                        found_span = Some(format!("line {}: {}", idx + 1, line.trim()));
                        break;
                    }
                }
            }
            let hint = match found_span {
                Some(span) => format!(" Did you mean near {span}?"),
                None => String::new(),
            };
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("target string not found in {path}.{hint}")),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        }
        let occurrences = text.matches(target).count() as i64;
        let new_text = text.replacen(target, replacement, 1);
        if let Err(err) = fs::write(&file_path, new_text.as_bytes()) {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("cannot write patch to {path}: {err}")),
            );
            return self.respond("patch", Value::Object(payload), Vec::new(), budget);
        }
        self.reset_read_state(path, &file_path);
        let receipt = CommandReceipt::new(
            vec!["patch".to_string(), path.to_string()],
            self.cwd.clone(),
            0,
            format!("patched 1 occurrence in {path}"),
            String::new(),
            now_utc_isoformat(),
            1,
        );
        let mut payload = Map::new();
        payload.insert("path".to_string(), Value::String(path.to_string()));
        payload.insert("patched".to_string(), Value::Bool(true));
        payload.insert("occurrences_found".to_string(), Value::from(occurrences));
        self.respond("patch", Value::Object(payload), vec![receipt], budget)
    }

    pub fn edit(
        &mut self,
        path: &str,
        search: &str,
        replace: &str,
        target: &str,
        replacement: &str,
        budget: i64,
    ) -> Response {
        let search_str = if !search.is_empty() { search } else { target };
        let mut replace_str = if !replace.is_empty() {
            replace.to_string()
        } else {
            replacement.to_string()
        };
        if search_str.trim().is_empty() {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(
                    "refused: search string is empty. edit() requires non-empty search text."
                        .to_string(),
                ),
            );
            return self.respond("edit", Value::Object(payload), Vec::new(), budget);
        }
        let file_path = match self.resolve_write_target(path) {
            Some(target_path) if target_path.is_file() => target_path,
            _ => {
                let mut payload = Map::new();
                payload.insert("path".to_string(), Value::String(path.to_string()));
                payload.insert("patched".to_string(), Value::Bool(false));
                payload.insert(
                    "error".to_string(),
                    Value::String(format!("file not found: {path}")),
                );
                return self.respond("edit", Value::Object(payload), Vec::new(), budget);
            }
        };
        let bytes = match fs::read(&file_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let mut payload = Map::new();
                payload.insert("path".to_string(), Value::String(path.to_string()));
                payload.insert("patched".to_string(), Value::Bool(false));
                payload.insert(
                    "error".to_string(),
                    Value::String(format!("cannot read {path}: {err}")),
                );
                return self.respond("edit", Value::Object(payload), Vec::new(), budget);
            }
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut matched_span: Option<String> = None;
        if text.contains(search_str) {
            matched_span = Some(search_str.to_string());
        } else {
            let file_lines = py_splitlines(&text, true);
            let search_lines: Vec<String> = py_splitlines(search_str, false)
                .iter()
                .map(|line| line.trim().to_string())
                .filter(|line| !line.is_empty())
                .collect();
            let n_search = search_lines.len();
            if n_search > 0 && file_lines.len() >= n_search {
                for i in 0..=(file_lines.len() - n_search) {
                    let window: Vec<String> = (0..n_search)
                        .map(|j| file_lines[i + j].trim().to_string())
                        .collect();
                    if window == search_lines {
                        let span = file_lines[i..i + n_search].concat();
                        if !search_str.ends_with('\n')
                            && span.ends_with('\n')
                            && !replace_str.ends_with('\n')
                        {
                            replace_str.push('\n');
                        }
                        matched_span = Some(span);
                        break;
                    }
                }
            }
        }
        let Some(span) = matched_span else {
            let search_lines = py_splitlines(search_str, false);
            let first_line = search_lines
                .first()
                .map(|line| line.trim().to_string())
                .unwrap_or_default();
            let mut found_line: Option<String> = None;
            if !first_line.is_empty() {
                for (idx, line) in py_splitlines(&text, false).iter().enumerate() {
                    if line.contains(first_line.as_str()) || first_line.contains(line.trim()) {
                        found_line = Some(format!("line {}: {}", idx + 1, line.trim()));
                        break;
                    }
                }
            }
            let hint = match found_line {
                Some(found) => format!(" Found near {found}."),
                None => String::new(),
            };
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!(
                    "target string not found in {path}.{hint} Use k.read('{path}') to inspect lines."
                )),
            );
            return self.respond("edit", Value::Object(payload), Vec::new(), budget);
        };
        let new_text = text.replacen(&span, &replace_str, 1);
        if let Err(err) = fs::write(&file_path, new_text.as_bytes()) {
            let mut payload = Map::new();
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("patched".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::String(format!("cannot write edit to {path}: {err}")),
            );
            return self.respond("edit", Value::Object(payload), Vec::new(), budget);
        }
        self.reset_read_state(path, &file_path);
        let receipt = CommandReceipt::new(
            vec!["edit".to_string(), path.to_string()],
            self.cwd.clone(),
            0,
            format!("edited 1 occurrence in {path}"),
            String::new(),
            now_utc_isoformat(),
            1,
        );
        let mut payload = Map::new();
        payload.insert("path".to_string(), Value::String(path.to_string()));
        payload.insert("patched".to_string(), Value::Bool(true));
        payload.insert("occurrences_found".to_string(), Value::from(1));
        self.respond("edit", Value::Object(payload), vec![receipt], budget)
    }

    pub fn exec(&mut self, cmd: &Value, timeout: i64, budget: i64) -> Result<Response> {
        let (argv, command_str) = match cmd {
            Value::String(s) => (
                vec!["bash".to_string(), "-c".to_string(), s.clone()],
                s.clone(),
            ),
            Value::Array(items) => {
                let argv: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let command_str = argv.join(" ");
                (argv, command_str)
            }
            _ => {
                return Err(KernelError::Type(
                    "cmd must be a string or list of strings".to_string(),
                ))
            }
        };
        let mut receipts = Vec::new();
        let receipt = self.run_argv(&argv, &mut receipts, None, Some(timeout), None)?;
        let (stdout_tail, _) = tail_text(&receipt.stdout, 2000);
        let (stderr_tail, _) = tail_text(&receipt.stderr, 2000);
        let mut payload = Map::new();
        payload.insert("command".to_string(), Value::String(command_str));
        payload.insert("returncode".to_string(), Value::from(receipt.returncode));
        payload.insert("timed_out".to_string(), Value::Bool(receipt.timed_out));
        payload.insert("stdout".to_string(), Value::String(stdout_tail));
        payload.insert("stderr".to_string(), Value::String(stderr_tail));
        Ok(self.respond("exec", Value::Object(payload), receipts, budget))
    }

    pub fn search(
        &mut self,
        pattern: &str,
        path: &str,
        include_tests: bool,
        context_lines: i64,
        budget: i64,
    ) -> Result<Response> {
        let search_key = format!("{pattern}::{path}");
        let count = self.search_counts.entry(search_key).or_insert(0);
        *count += 1;
        let count = *count;
        if count >= 3 {
            let mut payload = Map::new();
            payload.insert(
                "warning".to_string(),
                Value::String("HARNESS_SEARCH_SATURATION_LIMIT".to_string()),
            );
            payload.insert("pattern".to_string(), Value::String(pattern.to_string()));
            payload.insert("path".to_string(), Value::String(path.to_string()));
            payload.insert("inspections".to_string(), Value::from(count));
            payload.insert(
                "guidance".to_string(),
                Value::String(format!(
                    "You have searched pattern {} {count} times and have located the target symbols. Further searches of this pattern are blocked. Proceed directly to applying your fix with k.patch(path, target=..., replacement=...) or verifying with k.exec().",
                    python_repr(pattern)
                )),
            );
            return Ok(self.respond("search", Value::Object(payload), Vec::new(), budget));
        }
        let search_target = if path.is_empty() { "." } else { path };
        let mut argv: Vec<String> = [
            "grep",
            "-rnI",
            "-E",
            "--exclude-dir=.git",
            "--exclude-dir=.venv",
            "--exclude-dir=venv",
            "--exclude-dir=target",
            "--exclude-dir=node_modules",
            "--exclude-dir=__pycache__",
            "--exclude-dir=.pytest_cache",
            "--exclude-dir=.magellan",
            "--include=*.py",
            "--include=*.rs",
            "--include=*.toml",
            "--include=*.md",
            "--include=*.json",
            "--include=*.yaml",
            "--include=*.yml",
            "--include=*.sh",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        if search_target == "." && !include_tests {
            argv.push("--exclude-dir=tests".to_string());
        }
        if context_lines > 0 {
            argv.push("-C".to_string());
            argv.push(context_lines.to_string());
        }
        argv.push("-m".to_string());
        argv.push("50".to_string());
        argv.push("--".to_string());
        argv.push(pattern.to_string());
        argv.push(search_target.to_string());
        let mut receipts = Vec::new();
        let receipt = self.run_argv(&argv, &mut receipts, None, None, None)?;
        let lines: Vec<Value> = py_splitlines(&receipt.stdout, false)
            .into_iter()
            .filter(|line| !line.trim().is_empty())
            .take(50)
            .map(Value::String)
            .collect();
        let found = !lines.is_empty();
        let match_count = lines.len();
        let mut payload = Map::new();
        payload.insert("pattern".to_string(), Value::String(pattern.to_string()));
        payload.insert("found".to_string(), Value::Bool(found));
        payload.insert("match_count".to_string(), Value::from(match_count as i64));
        payload.insert("matches".to_string(), Value::Array(lines));
        if !found {
            payload.insert(
                "guidance".to_string(),
                Value::String(
                    "no matches in the repo. If the question asks about this feature, the honest answer is UNKNOWN."
                        .to_string(),
                ),
            );
        }
        Ok(self.respond("search", Value::Object(payload), receipts, budget))
    }

    pub fn audit_deliverables(
        &mut self,
        path: &str,
        claims: Option<&Value>,
        budget: i64,
        scan_scope: &str,
    ) -> Result<Response> {
        crate::audit::audit_deliverables(self, path, claims, budget, scan_scope)
    }

    // -- context wrapper verbs --------------------------------------------

    pub fn open_thread(
        &mut self,
        thread_id: &str,
        title: &str,
        invariants: Option<Vec<String>>,
        budget: i64,
    ) -> Response {
        let thread = self.context_graph.open_thread(thread_id, title, invariants);
        let mut payload = Map::new();
        payload.insert(
            "thread_id".to_string(),
            Value::String(thread.thread_id.clone()),
        );
        payload.insert("title".to_string(), Value::String(thread.title.clone()));
        payload.insert(
            "status".to_string(),
            Value::String(thread.status.as_str().to_string()),
        );
        payload.insert(
            "invariants".to_string(),
            Value::Array(
                thread
                    .invariants
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        self.respond("open_thread", Value::Object(payload), Vec::new(), budget)
    }

    pub fn close_thread(
        &mut self,
        thread_id: &str,
        summary: &str,
        archive_db_path: Option<&str>,
        budget: i64,
    ) -> Result<Response> {
        let db_path = self.archive_db(archive_db_path);
        let summary_card =
            self.context_graph
                .close_thread(thread_id, summary, Some(db_path.as_str()))?;
        let mut payload = Map::new();
        payload.insert(
            "thread_id".to_string(),
            Value::String(thread_id.to_string()),
        );
        payload.insert("status".to_string(), Value::String("ARCHIVED".to_string()));
        payload.insert("summary_card".to_string(), Value::String(summary_card));
        payload.insert("archived_to".to_string(), Value::String(db_path));
        Ok(self.respond("close_thread", Value::Object(payload), Vec::new(), budget))
    }

    pub fn recall_thread(
        &mut self,
        thread_id: &str,
        archive_db_path: Option<&str>,
        budget: i64,
    ) -> Response {
        let db_path = self.archive_db(archive_db_path);
        match self
            .context_graph
            .recall_thread(thread_id, Some(db_path.as_str()))
        {
            Ok(thread) => {
                let mut payload = Map::new();
                payload.insert("available".to_string(), Value::Bool(true));
                payload.insert(
                    "thread_id".to_string(),
                    Value::String(thread.thread_id.clone()),
                );
                payload.insert("title".to_string(), Value::String(thread.title.clone()));
                payload.insert(
                    "status".to_string(),
                    Value::String(thread.status.as_str().to_string()),
                );
                payload.insert(
                    "summary".to_string(),
                    thread
                        .summary
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                payload.insert(
                    "node_count".to_string(),
                    Value::from(thread.node_ids.len() as i64),
                );
                payload.insert(
                    "invariants".to_string(),
                    Value::Array(
                        thread
                            .invariants
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
                self.respond("recall_thread", Value::Object(payload), Vec::new(), budget)
            }
            Err(err) => {
                let mut payload = Map::new();
                payload.insert("available".to_string(), Value::Bool(false));
                payload.insert(
                    "thread_id".to_string(),
                    Value::String(thread_id.to_string()),
                );
                payload.insert(
                    "reason".to_string(),
                    Value::String(err.message().to_string()),
                );
                self.respond("recall_thread", Value::Object(payload), Vec::new(), budget)
            }
        }
    }

    pub fn inspect_node(
        &mut self,
        node_id: &str,
        archive_db_path: Option<&str>,
        budget: i64,
    ) -> Result<Response> {
        let db_path = self.archive_db(archive_db_path);
        let node_data = self
            .context_graph
            .inspect_node(node_id, Some(db_path.as_str()))?;
        Ok(self.respond("inspect_node", Value::Object(node_data), Vec::new(), budget))
    }

    pub fn compile_context(&self, max_tokens: i64, budget: i64) -> Response {
        let compiled_text = self.context_graph.compile_context(max_tokens);
        let mut payload = Map::new();
        payload.insert(
            "compiled_context".to_string(),
            Value::String(compiled_text.clone()),
        );
        payload.insert("max_tokens".to_string(), Value::from(max_tokens));
        payload.insert(
            "estimated_tokens".to_string(),
            Value::from((compiled_text.chars().count() / 4) as i64),
        );
        payload.insert(
            "active_thread".to_string(),
            self.context_graph
                .active_thread_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        self.respond(
            "compile_context",
            Value::Object(payload),
            Vec::new(),
            budget,
        )
    }

    pub fn list_plugins(&self, budget: i64) -> Response {
        let listing = self.plugins.listing();
        let count = listing.len() as i64;
        let mut payload = Map::new();
        payload.insert("plugins".to_string(), Value::Object(listing));
        payload.insert("count".to_string(), Value::from(count));
        self.respond("list_plugins", Value::Object(payload), Vec::new(), budget)
    }

    // -- ledger wrappers ---------------------------------------------------

    pub fn ledger_append(
        &mut self,
        session_id: &str,
        kind: &str,
        verdict: Option<&str>,
        payload: Value,
        receipts: &[Value],
        budget: i64,
    ) -> Result<Response> {
        crate::ledger::ledger_append(self, session_id, kind, verdict, payload, receipts, budget)
    }

    pub fn ledger_verify(&mut self, session_id: &str, budget: i64) -> Result<Response> {
        crate::ledger::ledger_verify(self, session_id, budget)
    }

    // -- plugin wrappers ---------------------------------------------------

    pub fn plugin_manifest(&mut self, plugin: &str) -> Result<Value> {
        self.plugins.plugin_manifest(plugin)
    }

    pub fn plugin_invoke(
        &mut self,
        plugin: &str,
        verb: &str,
        args: Option<&Map<String, Value>>,
        budget: i64,
    ) -> Result<Response> {
        self.plugins.plugin_invoke(plugin, verb, args, budget)
    }

    pub fn shutdown(&mut self) {
        self.plugins.shutdown();
    }
}

impl LedgerHost for Kernel {
    fn cwd(&self) -> &Path {
        Path::new(&self.cwd)
    }

    fn atheneum_db(&self) -> &Path {
        &self.atheneum_db
    }

    fn git_head(&self) -> Option<&str> {
        self.git_head.as_deref()
    }

    fn dbs(&self) -> Map<String, Value> {
        Kernel::dbs(self)
    }

    fn run(
        &mut self,
        argv: &[String],
        receipts: &mut Vec<CommandReceipt>,
    ) -> Result<CommandReceipt> {
        self.run_argv(argv, receipts, None, None, None)
    }
}
