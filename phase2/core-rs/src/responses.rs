//! Response envelope, provenance, budget estimation and truncation.
//!
//! Direct port of `grounded_kernel/responses.py`. Object key order is
//! semantically significant and preserved via `serde_json`'s `preserve_order`.

use crate::error::{KernelError, Result};
use crate::json::{default_json, now_utc_isoformat, pretty_json, py_truthy};
use crate::receipts::{is_receipt_object, CommandReceipt};
use serde_json::{Map, Value};

/// Exact `estimate_method` constant (contains U+2014 em dash).
pub const ESTIMATE_METHOD: &str =
    "len(json.dumps(payload)) // 4 \u{2014} heuristic chars-to-tokens estimate";

/// Provenance required on every response.
#[derive(Clone, Debug, PartialEq)]
pub struct Provenance {
    pub commands: Vec<CommandReceipt>,
    pub timestamp: String,
    pub dbs: Map<String, Value>,
    pub git_head: Option<String>,
}

impl Provenance {
    /// Typed constructor validating the non-empty timestamp.
    pub fn new(
        commands: Vec<CommandReceipt>,
        timestamp: String,
        dbs: Map<String, Value>,
        git_head: Option<String>,
    ) -> Result<Self> {
        if timestamp.is_empty() {
            return Err(KernelError::Kernel(
                "Provenance requires a non-empty timestamp.".to_string(),
            ));
        }
        Ok(Self {
            commands,
            timestamp,
            dbs,
            git_head,
        })
    }

    /// Construct from raw scenario JSON, applying the exact Python validation
    /// order and messages: timestamp first, then commands.
    pub fn from_raw(
        timestamp: &Value,
        commands: &Value,
        dbs: Map<String, Value>,
        git_head: Option<String>,
    ) -> Result<Self> {
        let timestamp = match timestamp {
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => {
                return Err(KernelError::Kernel(
                    "Provenance requires a non-empty timestamp.".to_string(),
                ))
            }
        };
        let commands_error = || {
            KernelError::Kernel(
                "Provenance.commands must be a list of CommandReceipt objects; hand-written provenance is a kernel bug."
                    .to_string(),
            )
        };
        let items = commands.as_array().ok_or_else(commands_error)?;
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            if is_receipt_object(item) {
                parsed.push(CommandReceipt::from_value(item)?);
            } else {
                return Err(commands_error());
            }
        }
        Ok(Self {
            commands: parsed,
            timestamp,
            dbs,
            git_head,
        })
    }

    /// Ordered dict: commands, timestamp, dbs, git_head.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "commands".to_string(),
            Value::Array(
                self.commands
                    .iter()
                    .map(|c| Value::Object(c.to_dict()))
                    .collect(),
            ),
        );
        map.insert(
            "timestamp".to_string(),
            Value::String(self.timestamp.clone()),
        );
        map.insert("dbs".to_string(), Value::Object(self.dbs.clone()));
        map.insert(
            "git_head".to_string(),
            self.git_head
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_dict())
    }
}

/// What a verb returns.
#[derive(Clone, Debug)]
pub struct Response {
    pub verb: String,
    pub payload: Value,
    pub provenance: Provenance,
    pub token_estimate: i64,
    pub budget: i64,
    pub truncated: bool,
    pub estimate_method: String,
}

impl Response {
    /// `not bool(payload.get("error"))` with Python truthiness.
    pub fn ok(&self) -> bool {
        match self.payload.as_object().and_then(|m| m.get("error")) {
            Some(error) => !py_truthy(error),
            None => true,
        }
    }

    pub fn receipts(&self) -> &[CommandReceipt] {
        &self.provenance.commands
    }

    /// `resp.get(key)` (None when missing or payload is not an object).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.payload.as_object().and_then(|map| map.get(key))
    }

    /// `resp.get(key, default)`.
    pub fn get_or(&self, key: &str, default: Value) -> Value {
        self.get(key).cloned().unwrap_or(default)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.payload
            .as_object()
            .map(|map| map.contains_key(key))
            .unwrap_or(false)
    }

    /// Ordered dict: verb, payload, token_estimate, estimate_method, budget,
    /// truncated, provenance.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("verb".to_string(), Value::String(self.verb.clone()));
        map.insert("payload".to_string(), self.payload.clone());
        map.insert(
            "token_estimate".to_string(),
            Value::from(self.token_estimate),
        );
        map.insert(
            "estimate_method".to_string(),
            Value::String(self.estimate_method.clone()),
        );
        map.insert("budget".to_string(), Value::from(self.budget));
        map.insert("truncated".to_string(), Value::Bool(self.truncated));
        map.insert(
            "provenance".to_string(),
            Value::Object(self.provenance.to_dict()),
        );
        map
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_dict())
    }

    /// Python `repr(resp)`.
    pub fn repr_string(&self) -> String {
        let flag = if self.truncated { " truncated" } else { "" };
        format!(
            "<Response {}: ~{} tok (budget {}){}, {} receipts>",
            self.verb,
            self.token_estimate,
            self.budget,
            flag,
            self.provenance.commands.len()
        )
    }

    /// Python `str(resp)` = `pretty_json(payload)`.
    pub fn str_string(&self) -> String {
        pretty_json(&self.payload)
    }

    /// Python slice indexing on `str(resp)`: character slice `[start:end]`.
    pub fn slice_chars(&self, start: usize, end: usize) -> String {
        self.str_string()
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    }
}

/// `len(default_json(payload).chars()) // 4` (encoder output is ASCII).
pub fn estimate(payload: &Value) -> i64 {
    (default_json(payload).chars().count() / 4) as i64
}

/// Alias matching the Python private helper name.
pub fn _estimate(payload: &Value) -> i64 {
    estimate(payload)
}

#[derive(Clone, Debug)]
enum PathSeg {
    Key(String),
    Index(usize),
}

fn get_at_mut<'a>(root: &'a mut Value, path: &[PathSeg]) -> Option<&'a mut Value> {
    let mut current = root;
    for seg in path {
        current = match seg {
            PathSeg::Key(key) => current.as_object_mut()?.get_mut(key)?,
            PathSeg::Index(index) => current.as_array_mut()?.get_mut(*index)?,
        };
    }
    Some(current)
}

fn visit_longest_list(
    node: &Value,
    path: &mut Vec<PathSeg>,
    best: &mut Option<(Vec<PathSeg>, usize)>,
) {
    match node {
        Value::Array(items) => {
            let len = items.len();
            if best.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
                *best = Some((path.clone(), len));
            }
            for (idx, item) in items.iter().enumerate() {
                path.push(PathSeg::Index(idx));
                visit_longest_list(item, path, best);
                path.pop();
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter() {
                path.push(PathSeg::Key(key.clone()));
                visit_longest_list(value, path, best);
                path.pop();
            }
        }
        _ => {}
    }
}

fn find_longest_list(root: &Value) -> Option<(Vec<PathSeg>, usize)> {
    let mut best = None;
    let mut path = Vec::new();
    visit_longest_list(root, &mut path, &mut best);
    best
}

fn visit_longest_string(
    node: &Value,
    path: &mut Vec<PathSeg>,
    best: &mut Option<(Vec<PathSeg>, usize)>,
) {
    match node {
        Value::Object(map) => {
            for (key, value) in map.iter() {
                if key == "truncation_note" {
                    continue;
                }
                path.push(PathSeg::Key(key.clone()));
                if let Value::String(s) = value {
                    let len = s.chars().count();
                    if best.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
                        *best = Some((path.clone(), len));
                    }
                } else {
                    visit_longest_string(value, path, best);
                }
                path.pop();
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                path.push(PathSeg::Index(idx));
                visit_longest_string(item, path, best);
                path.pop();
            }
        }
        _ => {}
    }
}

fn find_longest_string(root: &Value) -> Option<(Vec<PathSeg>, usize)> {
    let mut best = None;
    let mut path = Vec::new();
    visit_longest_string(root, &mut path, &mut best);
    best
}

/// One truncation pass. Returns true if anything was dropped.
pub fn shrink(payload: &mut Value, budget: i64) -> bool {
    let mut truncated = false;
    for _ in 0..100_000 {
        if estimate(payload) <= budget {
            break;
        }
        if let Some((path, len)) = find_longest_list(payload) {
            if len > 1 {
                if let Some(Value::Array(items)) = get_at_mut(payload, &path) {
                    items.pop();
                    truncated = true;
                    continue;
                }
            }
        }
        if let Some((path, len)) = find_longest_string(payload) {
            if len > 80 {
                if let Some(Value::String(s)) = get_at_mut(payload, &path) {
                    let keep = len / 2;
                    *s = s.chars().take(keep).collect();
                    truncated = true;
                    continue;
                }
            }
        }
        break;
    }
    truncated
}

/// Exact truncation note marker.
pub fn truncation_note(budget: i64) -> String {
    format!(
        "payload exceeded budget={budget} tokens ({ESTIMATE_METHOD}); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."
    )
}

/// Shrink payload until its estimate fits budget, stamping `truncated` and
/// `truncation_note` when the first pass dropped anything. Marker is never
/// removed. Returns the first-pass truncated flag.
pub fn enforce_budget(payload: &mut Value, budget: i64) -> bool {
    let truncated = shrink(payload, budget);
    if truncated {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("truncated".to_string(), Value::Bool(true));
            obj.insert(
                "truncation_note".to_string(),
                Value::String(truncation_note(budget)),
            );
        }
        let _ = shrink(payload, budget);
    }
    truncated
}

/// Single construction path for all verb responses.
pub fn make_response(
    verb: impl Into<String>,
    mut payload: Value,
    receipts: Vec<CommandReceipt>,
    dbs: Map<String, Value>,
    git_head: Option<String>,
    budget: i64,
) -> Response {
    let truncated = enforce_budget(&mut payload, budget);
    let token_estimate = estimate(&payload);
    let provenance = Provenance {
        commands: receipts,
        timestamp: now_utc_isoformat(),
        dbs,
        git_head,
    };
    Response {
        verb: verb.into(),
        payload,
        provenance,
        token_estimate,
        budget,
        truncated,
        estimate_method: ESTIMATE_METHOD.to_string(),
    }
}
