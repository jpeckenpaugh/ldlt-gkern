//! Topological Context Graph, thread archival, and tiered context compilation.
//!
//! Direct port of `grounded_kernel/context_graph.py` (in-scope API only;
//! `MechanicalTaskLedger` is intentionally omitted per Phase 2 gap G-01).

use crate::error::{KernelError, Result};
use crate::json::{default_json, now_utc_isoformat, python_str};
use crate::sqlite::{Connection, SqliteError, Step};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Insertion-ordered string-keyed map matching Python `dict` semantics
/// (inserting an existing key replaces its value but keeps its position).
#[derive(Clone, Debug)]
pub struct OrderedMap<V> {
    keys: Vec<String>,
    values: HashMap<String, V>,
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            values: HashMap::new(),
        }
    }
}

impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.values.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.values.get_mut(key)
    }

    /// Insert or replace; existing keys keep their original insertion slot.
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        if let Some(existing) = self.values.get_mut(&key) {
            return Some(std::mem::replace(existing, value));
        }
        self.keys.push(key.clone());
        self.values.insert(key, value);
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let value = self.values.remove(key)?;
        if let Some(pos) = self.keys.iter().position(|k| k == key) {
            self.keys.remove(pos);
        }
        Some(value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.keys
            .iter()
            .filter_map(|key| self.values.get(key).map(|value| (key, value)))
    }

    pub fn keys(&self) -> &[String] {
        &self.keys
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    Open,
    Resolved,
    Archived,
    Rejected,
}

impl ThreadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Resolved => "RESOLVED",
            Self::Archived => "ARCHIVED",
            Self::Rejected => "REJECTED",
        }
    }

    pub fn from_status_str(value: &str) -> Option<Self> {
        match value {
            "OPEN" => Some(Self::Open),
            "RESOLVED" => Some(Self::Resolved),
            "ARCHIVED" => Some(Self::Archived),
            "REJECTED" => Some(Self::Rejected),
            _ => None,
        }
    }
}

impl std::fmt::Display for ThreadStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextNode {
    pub node_id: String,
    pub kind: String,
    pub label: String,
    pub payload: Map<String, Value>,
    pub thread_id: Option<String>,
    pub created_at: String,
}

impl ContextNode {
    pub fn new(
        node_id: impl Into<String>,
        kind: impl Into<String>,
        label: impl Into<String>,
        payload: Map<String, Value>,
        thread_id: Option<String>,
        created_at: String,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            kind: kind.into(),
            label: label.into(),
            payload,
            thread_id,
            created_at,
        }
    }

    /// `max(1, len(f"{kind}:{label} {json.dumps(payload)}") // 4)`.
    pub fn estimated_tokens(&self) -> i64 {
        let payload_json = default_json(&Value::Object(self.payload.clone()));
        let text = format!("{}:{} {}", self.kind, self.label, payload_json);
        ((text.chars().count() / 4) as i64).max(1)
    }

    /// `[kind:node_id] label` plus ` [exit:<python str>]` if payload has
    /// `exit_code`.
    pub fn to_l0_card(&self) -> String {
        let mut meta = String::new();
        if let Some(exit_code) = self.payload.get("exit_code") {
            meta = format!(" [exit:{}]", python_str(exit_code));
        }
        format!("[{}:{}] {}{}", self.kind, self.node_id, self.label, meta)
    }

    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("node_id".to_string(), Value::String(self.node_id.clone()));
        map.insert("kind".to_string(), Value::String(self.kind.clone()));
        map.insert("label".to_string(), Value::String(self.label.clone()));
        map.insert("payload".to_string(), Value::Object(self.payload.clone()));
        map.insert(
            "thread_id".to_string(),
            self.thread_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert(
            "created_at".to_string(),
            Value::String(self.created_at.clone()),
        );
        map
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_dict())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextEdge {
    pub from_node: String,
    pub to_node: String,
    pub relation: String,
    pub weight: f64,
}

impl ContextEdge {
    pub fn new(
        from_node: impl Into<String>,
        to_node: impl Into<String>,
        relation: impl Into<String>,
        weight: f64,
    ) -> Self {
        Self {
            from_node: from_node.into(),
            to_node: to_node.into(),
            relation: relation.into(),
            weight,
        }
    }

    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "from_node".to_string(),
            Value::String(self.from_node.clone()),
        );
        map.insert("to_node".to_string(), Value::String(self.to_node.clone()));
        map.insert("relation".to_string(), Value::String(self.relation.clone()));
        map.insert("weight".to_string(), Value::from(self.weight));
        map
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.to_dict())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub thread_id: String,
    pub title: String,
    pub status: ThreadStatus,
    pub invariants: Vec<String>,
    pub node_ids: Vec<String>,
    pub summary: Option<String>,
    pub created_at: String,
    pub closed_at: Option<String>,
}

impl Thread {
    /// `[Thread:{thread_id} ({status})] {title} -> {summary or "No summary recorded."}`.
    pub fn to_summary_card(&self) -> String {
        let summary_text = match self.summary.as_deref() {
            Some(text) if !text.is_empty() => text,
            _ => "No summary recorded.",
        };
        format!(
            "[Thread:{} ({})] {} -> {}",
            self.thread_id,
            self.status.as_str(),
            self.title,
            summary_text
        )
    }

    pub fn to_dict(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "thread_id".to_string(),
            Value::String(self.thread_id.clone()),
        );
        map.insert("title".to_string(), Value::String(self.title.clone()));
        map.insert(
            "status".to_string(),
            Value::String(self.status.as_str().to_string()),
        );
        map.insert(
            "invariants".to_string(),
            Value::Array(self.invariants.iter().cloned().map(Value::String).collect()),
        );
        map.insert(
            "node_ids".to_string(),
            Value::Array(self.node_ids.iter().cloned().map(Value::String).collect()),
        );
        map.insert(
            "summary".to_string(),
            self.summary
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert(
            "created_at".to_string(),
            Value::String(self.created_at.clone()),
        );
        map.insert(
            "closed_at".to_string(),
            self.closed_at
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

const THREADS_ARCHIVE_DDL: &str = "CREATE TABLE IF NOT EXISTS threads_archive (
    thread_id TEXT PRIMARY KEY,
    session_id TEXT,
    title TEXT,
    status TEXT,
    summary TEXT,
    invariants TEXT,
    node_ids TEXT,
    created_at TEXT,
    closed_at TEXT
)";

const THREAD_NODES_ARCHIVE_DDL: &str = "CREATE TABLE IF NOT EXISTS thread_nodes_archive (
    node_id TEXT PRIMARY KEY,
    thread_id TEXT,
    kind TEXT,
    label TEXT,
    payload TEXT,
    created_at TEXT
)";

#[derive(Clone, Debug)]
pub struct ContextGraph {
    pub session_id: String,
    pub nodes: OrderedMap<ContextNode>,
    pub edges: Vec<ContextEdge>,
    pub threads: OrderedMap<Thread>,
    pub active_thread_id: Option<String>,
    pub root_invariants: Vec<String>,
}

impl Default for ContextGraph {
    fn default() -> Self {
        Self::new("default")
    }
}

fn sqlite_to_kernel(err: SqliteError) -> KernelError {
    KernelError::Kernel(err.to_string())
}

fn string_array_value(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

fn parse_string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_object(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

impl ContextGraph {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            nodes: OrderedMap::new(),
            edges: Vec::new(),
            threads: OrderedMap::new(),
            active_thread_id: None,
            root_invariants: Vec::new(),
        }
    }

    pub fn set_root_invariants(&mut self, invariants: Vec<String>) {
        self.root_invariants = invariants;
    }

    pub fn add_node(
        &mut self,
        node_id: &str,
        kind: &str,
        label: &str,
        payload: Option<Map<String, Value>>,
        thread_id: Option<String>,
    ) -> Result<ContextNode> {
        if self.nodes.contains_key(node_id) {
            return Err(KernelError::Value(format!(
                "Node with id \"{node_id}\" already exists"
            )));
        }
        let tid = thread_id
            .filter(|t| !t.is_empty())
            .or_else(|| self.active_thread_id.clone());
        let node = ContextNode {
            node_id: node_id.to_string(),
            kind: kind.to_string(),
            label: label.to_string(),
            payload: payload.unwrap_or_default(),
            thread_id: tid.clone(),
            created_at: now_utc_isoformat(),
        };
        self.nodes.insert(node_id.to_string(), node.clone());
        if let Some(tid) = tid {
            if let Some(thread) = self.threads.get_mut(&tid) {
                thread.node_ids.push(node_id.to_string());
            }
        }
        Ok(node)
    }

    pub fn get_node(&self, node_id: &str) -> Option<&ContextNode> {
        self.nodes.get(node_id)
    }

    pub fn inspect_node(
        &mut self,
        node_id: &str,
        archive_db_path: Option<&str>,
    ) -> Result<Map<String, Value>> {
        if let Some(node) = self.nodes.get(node_id) {
            return Ok(node.to_dict());
        }
        if let Some(db_path) = archive_db_path.filter(|p| !p.is_empty()) {
            if Path::new(db_path).exists() {
                let conn = Connection::open(Path::new(db_path)).map_err(sqlite_to_kernel)?;
                let mut stmt = conn
                    .prepare(
                        "SELECT node_id, thread_id, kind, label, payload, created_at \
                         FROM thread_nodes_archive WHERE node_id = ?",
                    )
                    .map_err(sqlite_to_kernel)?;
                stmt.bind_text(1, node_id).map_err(sqlite_to_kernel)?;
                let step = stmt.step().map_err(sqlite_to_kernel)?;
                if let Step::Row = step {
                    let nid = stmt.column_text(0).unwrap_or_default();
                    let tid = stmt.column_text(1);
                    let kind = stmt.column_text(2).unwrap_or_default();
                    let label = stmt.column_text(3).unwrap_or_default();
                    let payload_json = stmt.column_text(4).unwrap_or_default();
                    let created_at = stmt.column_text(5).unwrap_or_default();
                    drop(stmt);
                    drop(conn);
                    let payload_value: Value = serde_json::from_str(&payload_json)
                        .map_err(|e| KernelError::Value(e.to_string()))?;
                    let payload = payload_value.as_object().cloned().unwrap_or_default();
                    let node = ContextNode {
                        node_id: nid.clone(),
                        kind: kind.clone(),
                        label: label.clone(),
                        payload: payload.clone(),
                        thread_id: tid.clone(),
                        created_at: created_at.clone(),
                    };
                    self.nodes.insert(nid.clone(), node);
                    let mut map = Map::new();
                    map.insert("node_id".to_string(), Value::String(nid));
                    map.insert("kind".to_string(), Value::String(kind));
                    map.insert("label".to_string(), Value::String(label));
                    map.insert("payload".to_string(), Value::Object(payload));
                    map.insert(
                        "thread_id".to_string(),
                        tid.map(Value::String).unwrap_or(Value::Null),
                    );
                    map.insert("created_at".to_string(), Value::String(created_at));
                    return Ok(map);
                }
            }
        }
        Err(KernelError::Value(format!(
            "Node \"{node_id}\" not found in memory or archive"
        )))
    }

    pub fn add_edge(
        &mut self,
        from_node: &str,
        to_node: &str,
        relation: &str,
        weight: f64,
    ) -> Result<ContextEdge> {
        if !self.nodes.contains_key(from_node) {
            return Err(KernelError::Value(format!(
                "Source node \"{from_node}\" does not exist"
            )));
        }
        if !self.nodes.contains_key(to_node) {
            return Err(KernelError::Value(format!(
                "Target node \"{to_node}\" does not exist"
            )));
        }
        let edge = ContextEdge {
            from_node: from_node.to_string(),
            to_node: to_node.to_string(),
            relation: relation.to_string(),
            weight,
        };
        self.edges.push(edge.clone());
        Ok(edge)
    }

    pub fn open_thread(
        &mut self,
        thread_id: &str,
        title: &str,
        invariants: Option<Vec<String>>,
    ) -> Thread {
        let thread = Thread {
            thread_id: thread_id.to_string(),
            title: title.to_string(),
            status: ThreadStatus::Open,
            invariants: invariants.unwrap_or_default(),
            node_ids: Vec::new(),
            summary: None,
            created_at: now_utc_isoformat(),
            closed_at: None,
        };
        self.threads.insert(thread_id.to_string(), thread.clone());
        self.active_thread_id = Some(thread_id.to_string());
        thread
    }

    pub fn close_thread(
        &mut self,
        thread_id: &str,
        summary: &str,
        archive_db_path: Option<&str>,
    ) -> Result<String> {
        let Some(mut thread) = self.threads.get(thread_id).cloned() else {
            return Err(KernelError::Value(format!(
                "Thread \"{thread_id}\" not found"
            )));
        };
        thread.status = ThreadStatus::Archived;
        thread.summary = Some(summary.to_string());
        thread.closed_at = Some(now_utc_isoformat());
        self.threads.insert(thread_id.to_string(), thread.clone());
        if let Some(db_path) = archive_db_path.filter(|p| !p.is_empty()) {
            self.archive_thread_to_sqlite(&thread, db_path)?;
        }
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.active_thread_id = None;
        }
        Ok(thread.to_summary_card())
    }

    pub fn recall_thread(
        &mut self,
        thread_id: &str,
        archive_db_path: Option<&str>,
    ) -> Result<Thread> {
        if let Some(thread) = self.threads.get(thread_id) {
            return Ok(thread.clone());
        }
        if let Some(db_path) = archive_db_path.filter(|p| !p.is_empty()) {
            if let Some(thread) = self.load_thread_from_sqlite(thread_id, db_path)? {
                self.threads.insert(thread_id.to_string(), thread.clone());
                return Ok(thread);
            }
        }
        Err(KernelError::Value(format!(
            "Thread \"{thread_id}\" not found in memory or archive"
        )))
    }

    pub fn export_subthread(&self, thread_id: &str) -> Result<Map<String, Value>> {
        let Some(thread) = self.threads.get(thread_id) else {
            return Err(KernelError::Value(format!(
                "Thread \"{thread_id}\" not found"
            )));
        };
        let mut nodes_data = Vec::new();
        for nid in &thread.node_ids {
            if let Some(node) = self.nodes.get(nid) {
                nodes_data.push(Value::Object(node.to_dict()));
            }
        }
        let node_id_set: HashSet<&str> = thread.node_ids.iter().map(String::as_str).collect();
        let mut edges_data = Vec::new();
        for edge in &self.edges {
            if node_id_set.contains(edge.from_node.as_str())
                && node_id_set.contains(edge.to_node.as_str())
            {
                edges_data.push(Value::Object(edge.to_dict()));
            }
        }
        let mut map = Map::new();
        map.insert(
            "thread_id".to_string(),
            Value::String(thread.thread_id.clone()),
        );
        map.insert("title".to_string(), Value::String(thread.title.clone()));
        map.insert(
            "status".to_string(),
            Value::String(thread.status.as_str().to_string()),
        );
        map.insert(
            "invariants".to_string(),
            string_array_value(&thread.invariants),
        );
        map.insert("node_ids".to_string(), string_array_value(&thread.node_ids));
        map.insert(
            "summary".to_string(),
            thread
                .summary
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert(
            "created_at".to_string(),
            Value::String(thread.created_at.clone()),
        );
        map.insert(
            "closed_at".to_string(),
            thread
                .closed_at
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert("nodes".to_string(), Value::Array(nodes_data));
        map.insert("edges".to_string(), Value::Array(edges_data));
        Ok(map)
    }

    pub fn merge_subthread(
        &mut self,
        subthread_data: &Map<String, Value>,
        parent_thread_id: Option<&str>,
    ) -> Result<Thread> {
        let tid = subthread_data
            .get("thread_id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::Value("subthread missing thread_id".to_string()))?
            .to_string();
        let status = subthread_data
            .get("status")
            .and_then(Value::as_str)
            .and_then(ThreadStatus::from_status_str)
            .unwrap_or(ThreadStatus::Resolved);
        let title = subthread_data
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Subthread {tid}"));
        let invariants = parse_string_list(subthread_data.get("invariants"));
        let node_ids = parse_string_list(subthread_data.get("node_ids"));
        let summary = subthread_data
            .get("summary")
            .and_then(Value::as_str)
            .map(str::to_string);
        let created_at = subthread_data
            .get("created_at")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(now_utc_isoformat);
        let closed_at = subthread_data
            .get("closed_at")
            .and_then(Value::as_str)
            .map(str::to_string);
        let thread = Thread {
            thread_id: tid.clone(),
            title,
            status,
            invariants,
            node_ids,
            summary,
            created_at,
            closed_at,
        };
        self.threads.insert(tid.clone(), thread.clone());

        if let Some(nodes) = subthread_data.get("nodes").and_then(Value::as_array) {
            for nd in nodes {
                let Some(nd_obj) = nd.as_object() else {
                    continue;
                };
                let Some(nid) = nd_obj.get("node_id").and_then(Value::as_str) else {
                    continue;
                };
                let kind = nd_obj
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("action")
                    .to_string();
                let label = nd_obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let payload = parse_object(nd_obj.get("payload"));
                let created = nd_obj
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(now_utc_isoformat);
                let node = ContextNode {
                    node_id: nid.to_string(),
                    kind,
                    label,
                    payload,
                    thread_id: Some(tid.clone()),
                    created_at: created,
                };
                self.nodes.insert(nid.to_string(), node);
            }
        }

        if let Some(edges) = subthread_data.get("edges").and_then(Value::as_array) {
            for ed in edges {
                let Some(ed_obj) = ed.as_object() else {
                    continue;
                };
                let Some(from) = ed_obj.get("from_node").and_then(Value::as_str) else {
                    continue;
                };
                let Some(to) = ed_obj.get("to_node").and_then(Value::as_str) else {
                    continue;
                };
                if self.nodes.contains_key(from) && self.nodes.contains_key(to) {
                    let relation = ed_obj
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or("subtask_of")
                        .to_string();
                    let weight = ed_obj.get("weight").and_then(Value::as_f64).unwrap_or(1.0);
                    self.edges.push(ContextEdge {
                        from_node: from.to_string(),
                        to_node: to.to_string(),
                        relation,
                        weight,
                    });
                }
            }
        }

        let ptid = parent_thread_id
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .or_else(|| self.active_thread_id.clone().filter(|p| !p.is_empty()));
        if let Some(ptid) = ptid {
            if let Some(parent_thread) = self.threads.get(&ptid) {
                if let (Some(child_lead), Some(parent_lead)) = (
                    thread.node_ids.last().cloned(),
                    parent_thread.node_ids.last().cloned(),
                ) {
                    if self.nodes.contains_key(&child_lead) && self.nodes.contains_key(&parent_lead)
                    {
                        self.edges.push(ContextEdge {
                            from_node: child_lead,
                            to_node: parent_lead,
                            relation: "subtask_of".to_string(),
                            weight: 1.0,
                        });
                    }
                }
            }
        }
        Ok(thread)
    }

    pub fn archive_rejected_subthread(
        &mut self,
        subthread_data: &Map<String, Value>,
        reason: &str,
        archive_db_path: Option<&str>,
    ) -> Result<()> {
        let tid = subthread_data
            .get("thread_id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::Value("subthread missing thread_id".to_string()))?
            .to_string();
        let title = subthread_data
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Subthread {tid}"));
        let invariants = parse_string_list(subthread_data.get("invariants"));
        let node_ids = parse_string_list(subthread_data.get("node_ids"));
        let created_at = subthread_data
            .get("created_at")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(now_utc_isoformat);
        let thread = Thread {
            thread_id: tid.clone(),
            title,
            status: ThreadStatus::Rejected,
            invariants,
            node_ids,
            summary: Some(format!("REJECTED: {reason}")),
            created_at,
            closed_at: Some(now_utc_isoformat()),
        };
        if let Some(db_path) = archive_db_path.filter(|p| !p.is_empty()) {
            let nodes = subthread_data
                .get("nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for nd in &nodes {
                let Some(nd_obj) = nd.as_object() else {
                    continue;
                };
                let Some(nid) = nd_obj.get("node_id").and_then(Value::as_str) else {
                    continue;
                };
                let kind = nd_obj
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("action")
                    .to_string();
                let label = nd_obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let payload = parse_object(nd_obj.get("payload"));
                let created = nd_obj
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(now_utc_isoformat);
                let node = ContextNode {
                    node_id: nid.to_string(),
                    kind,
                    label,
                    payload,
                    thread_id: Some(tid.clone()),
                    created_at: created,
                };
                self.nodes.insert(nid.to_string(), node);
            }
            self.archive_thread_to_sqlite(&thread, db_path)?;
            for nd in &nodes {
                if let Some(nid) = nd.get("node_id").and_then(Value::as_str) {
                    self.nodes.remove(nid);
                }
            }
        }
        Ok(())
    }

    pub fn compile_context(&self, max_tokens: i64) -> String {
        let mut tier0_lines = vec!["[TIER 0: ROOT INVARIANTS]".to_string()];
        for inv in &self.root_invariants {
            tier0_lines.push(format!("- {inv}"));
        }

        let mut tier1_lines = vec!["[TIER 1: ACTIVE THREAD & MIND-MAP]".to_string()];
        let active_thread = self
            .active_thread_id
            .as_deref()
            .filter(|tid| !tid.is_empty())
            .and_then(|tid| self.threads.get(tid));
        if let Some(active) = active_thread {
            tier1_lines.push(format!(
                "Active Thread: {} ({})",
                active.title, active.thread_id
            ));
            for inv in &active.invariants {
                tier1_lines.push(format!("  - Invariant: {inv}"));
            }
        } else {
            tier1_lines.push("No active thread.".to_string());
        }
        for (tid, thread) in self.threads.iter() {
            if self.active_thread_id.as_deref() != Some(tid.as_str())
                && matches!(
                    thread.status,
                    ThreadStatus::Archived | ThreadStatus::Resolved
                )
            {
                tier1_lines.push(format!("  {}", thread.to_summary_card()));
            }
        }

        let mut tier2_lines = vec!["[TIER 2: WORKING SET & OBSERVATIONS]".to_string()];
        let active_nodes: Vec<&ContextNode> = if let Some(active) = active_thread {
            active
                .node_ids
                .iter()
                .filter_map(|nid| self.nodes.get(nid))
                .collect()
        } else {
            self.nodes.iter().map(|(_, node)| node).collect()
        };

        let tier0_text = tier0_lines.join("\n");
        let tier1_text = tier1_lines.join("\n");
        let used_so_far = ((tier0_text.chars().count() + tier1_text.chars().count()) / 4) as i64;
        let tier2_budget = 100.max(max_tokens - used_so_far - 200);
        let current_tier2_size: i64 = active_nodes.iter().map(|n| n.estimated_tokens()).sum();
        if current_tier2_size <= tier2_budget {
            for node in &active_nodes {
                tier2_lines.push(format!("• [{}:{}] {}", node.kind, node.node_id, node.label));
                if !node.payload.is_empty() {
                    let payload_json = default_json(&Value::Object(node.payload.clone()));
                    tier2_lines.push(format!("  Payload: {payload_json}"));
                }
            }
        } else {
            for node in &active_nodes {
                tier2_lines.push(format!("• {}", node.to_l0_card()));
            }
        }
        [tier0_text, tier1_text, tier2_lines.join("\n")].join("\n\n")
    }

    fn archive_thread_to_sqlite(&self, thread: &Thread, db_path: &str) -> Result<()> {
        if let Some(parent) = Path::new(db_path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| KernelError::Kernel(e.to_string()))?;
            }
        }
        let conn = Connection::open(Path::new(db_path)).map_err(sqlite_to_kernel)?;
        conn.exec_batch(THREADS_ARCHIVE_DDL)
            .map_err(sqlite_to_kernel)?;
        conn.exec_batch(THREAD_NODES_ARCHIVE_DDL)
            .map_err(sqlite_to_kernel)?;
        {
            let mut stmt = conn
                .prepare(
                    "INSERT OR REPLACE INTO threads_archive \
                     (thread_id, session_id, title, status, summary, invariants, node_ids, created_at, closed_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .map_err(sqlite_to_kernel)?;
            let invariants_json = default_json(&string_array_value(&thread.invariants));
            let node_ids_json = default_json(&string_array_value(&thread.node_ids));
            stmt.bind_text(1, &thread.thread_id)
                .map_err(sqlite_to_kernel)?;
            stmt.bind_text(2, &self.session_id)
                .map_err(sqlite_to_kernel)?;
            stmt.bind_text(3, &thread.title).map_err(sqlite_to_kernel)?;
            stmt.bind_text(4, thread.status.as_str())
                .map_err(sqlite_to_kernel)?;
            stmt.bind_opt_text(5, thread.summary.as_deref())
                .map_err(sqlite_to_kernel)?;
            stmt.bind_text(6, &invariants_json)
                .map_err(sqlite_to_kernel)?;
            stmt.bind_text(7, &node_ids_json)
                .map_err(sqlite_to_kernel)?;
            stmt.bind_text(8, &thread.created_at)
                .map_err(sqlite_to_kernel)?;
            stmt.bind_opt_text(9, thread.closed_at.as_deref())
                .map_err(sqlite_to_kernel)?;
            match stmt.step().map_err(sqlite_to_kernel)? {
                Step::Done => {}
                Step::Row => {}
            }
            stmt.finalize().map_err(sqlite_to_kernel)?;
        }
        for nid in &thread.node_ids {
            if let Some(node) = self.nodes.get(nid) {
                let mut stmt = conn
                    .prepare(
                        "INSERT OR REPLACE INTO thread_nodes_archive \
                         (node_id, thread_id, kind, label, payload, created_at) \
                         VALUES (?, ?, ?, ?, ?, ?)",
                    )
                    .map_err(sqlite_to_kernel)?;
                let payload_json = default_json(&Value::Object(node.payload.clone()));
                stmt.bind_text(1, &node.node_id).map_err(sqlite_to_kernel)?;
                stmt.bind_text(2, &thread.thread_id)
                    .map_err(sqlite_to_kernel)?;
                stmt.bind_text(3, &node.kind).map_err(sqlite_to_kernel)?;
                stmt.bind_text(4, &node.label).map_err(sqlite_to_kernel)?;
                stmt.bind_text(5, &payload_json).map_err(sqlite_to_kernel)?;
                stmt.bind_text(6, &node.created_at)
                    .map_err(sqlite_to_kernel)?;
                match stmt.step().map_err(sqlite_to_kernel)? {
                    Step::Done => {}
                    Step::Row => {}
                }
                stmt.finalize().map_err(sqlite_to_kernel)?;
            }
        }
        Ok(())
    }

    fn load_thread_from_sqlite(
        &mut self,
        thread_id: &str,
        db_path: &str,
    ) -> Result<Option<Thread>> {
        if !Path::new(db_path).exists() {
            return Ok(None);
        }
        let conn = match Connection::open(Path::new(db_path)) {
            Ok(conn) => conn,
            Err(_) => return Ok(None),
        };
        let row = {
            let mut stmt = match conn.prepare(
                "SELECT thread_id, title, status, summary, invariants, node_ids, created_at, closed_at \
                 FROM threads_archive WHERE thread_id = ?",
            ) {
                Ok(stmt) => stmt,
                Err(_) => return Ok(None),
            };
            if stmt.bind_text(1, thread_id).is_err() {
                return Ok(None);
            }
            match stmt.step() {
                Ok(Step::Row) => {
                    let row = (
                        stmt.column_text(0),
                        stmt.column_text(1),
                        stmt.column_text(2),
                        stmt.column_text(3),
                        stmt.column_text(4),
                        stmt.column_text(5),
                        stmt.column_text(6),
                        stmt.column_text(7),
                    );
                    Some(row)
                }
                Ok(Step::Done) => None,
                Err(_) => return Ok(None),
            }
        };
        let Some((
            tid_opt,
            title_opt,
            status_opt,
            summary,
            inv_json_opt,
            node_ids_json_opt,
            created_opt,
            closed_at,
        )) = row
        else {
            return Ok(None);
        };
        let tid = tid_opt.unwrap_or_default();
        let title = title_opt.unwrap_or_default();
        let status_str = status_opt.unwrap_or_default();
        let status = ThreadStatus::from_status_str(&status_str).ok_or_else(|| {
            KernelError::Value(format!("'{status_str}' is not a valid ThreadStatus"))
        })?;
        let node_ids_json = node_ids_json_opt.unwrap_or_default();
        let node_ids_value: Value =
            serde_json::from_str(&node_ids_json).map_err(|e| KernelError::Value(e.to_string()))?;
        let node_ids = parse_string_list(Some(&node_ids_value));
        let inv_json = inv_json_opt.unwrap_or_default();
        let inv_value: Value =
            serde_json::from_str(&inv_json).map_err(|e| KernelError::Value(e.to_string()))?;
        let invariants = parse_string_list(Some(&inv_value));
        let created_at = created_opt.unwrap_or_default();

        let node_rows = {
            let mut stmt = match conn.prepare(
                "SELECT node_id, kind, label, payload, created_at \
                 FROM thread_nodes_archive WHERE thread_id = ?",
            ) {
                Ok(stmt) => stmt,
                Err(_) => return Ok(None),
            };
            if stmt.bind_text(1, thread_id).is_err() {
                return Ok(None);
            }
            let mut rows = Vec::new();
            loop {
                match stmt.step() {
                    Ok(Step::Row) => {
                        rows.push((
                            stmt.column_text(0),
                            stmt.column_text(1),
                            stmt.column_text(2),
                            stmt.column_text(3),
                            stmt.column_text(4),
                        ));
                    }
                    Ok(Step::Done) => break,
                    Err(_) => return Ok(None),
                }
            }
            rows
        };
        for (nid_opt, kind, label, payload_json, n_created) in node_rows {
            let nid = nid_opt.unwrap_or_default();
            if !self.nodes.contains_key(&nid) {
                let payload_json = payload_json.unwrap_or_default();
                let payload_value: Value = serde_json::from_str(&payload_json)
                    .map_err(|e| KernelError::Value(e.to_string()))?;
                let payload = payload_value.as_object().cloned().unwrap_or_default();
                let node = ContextNode {
                    node_id: nid.clone(),
                    kind: kind.unwrap_or_default(),
                    label: label.unwrap_or_default(),
                    payload,
                    thread_id: Some(tid.clone()),
                    created_at: n_created.unwrap_or_default(),
                };
                self.nodes.insert(nid, node);
            }
        }
        Ok(Some(Thread {
            thread_id: tid,
            title,
            status,
            invariants,
            node_ids,
            summary,
            created_at,
            closed_at,
        }))
    }
}
