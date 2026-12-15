//! Embedded at-rest plugin registry, lazy handles, quarantine, and bridge
//! orchestration for the Phase 2 plugin boundary.
//!
//! Mirrors `grounded_kernel/plugins/__init__.py`: the static 13-entry registry
//! serves `status`/`list_plugins` without touching the sidecar; handles load
//! lazily via `bridge.rs`; all `Response` construction uses core
//! `make_response`.

use crate::bridge::{Bridge, BridgeConfig, BridgeError, RpcError, SessionContext};
use crate::error::{KernelError, Result};
use crate::json::python_repr;
use crate::receipts::CommandReceipt;
use crate::responses::{make_response, Response};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

/// One static registry entry.
#[derive(Clone, Copy, Debug)]
pub struct RegistryEntry {
    pub name: &'static str,
    pub module: &'static str,
    pub purpose: &'static str,
    pub verbs: &'static [(&'static str, &'static str)],
}

/// Exact embedded copy of `grounded_kernel.plugins._PLUGIN_REGISTRY` in source
/// insertion order (verb order is observable in unknown-verb messages).
pub const REGISTRY: [RegistryEntry; 13] = [
    RegistryEntry {
        name: "atheneum",
        module: "grounded_kernel.plugins.atheneum",
        purpose: "atheneum memory graph: decision threads, task kanban, session digests",
        verbs: &[
            (
                "thread",
                "thread(query, depth=3, budget=400) — walk a decision chain (caused_by/led_to), typed subgraphs",
            ),
            (
                "tasks",
                "tasks(status=None, budget=300) — task kanban list, typed payloads",
            ),
            (
                "task_done",
                "task_done(task_id, budget=200) — mark a task DONE",
            ),
            (
                "digest",
                "digest(tokens=500, budget=400) — bounded session bootstrap digest",
            ),
        ],
    },
    RegistryEntry {
        name: "envoy",
        module: "grounded_kernel.plugins.envoy",
        purpose: "envoy coordination bus: messages, heartbeat, agent presence",
        verbs: &[
            (
                "send_message",
                "send_message(to, text, budget=300) — POST /messages as a direct message",
            ),
            (
                "messages",
                "messages(since=None, limit=50, budget=400) — poll this agent's inbox (GET /messages)",
            ),
            (
                "heartbeat",
                "heartbeat(status=None, budget=200) — POST /heartbeat for this agent",
            ),
            (
                "agents",
                "agents(budget=400) — list registered agents (GET /agents)",
            ),
        ],
    },
    RegistryEntry {
        name: "context_manage",
        module: "grounded_kernel.plugins.context_manage",
        purpose: "model-callable context management: inspect and manage context segment policy & state",
        verbs: &[
            (
                "context_inspect",
                "context_inspect(session='default', budget=400) — typed, token-budgeted context segment listing with provenance receipts",
            ),
            (
                "context_manage",
                "context_manage(action, target, session='default', new_budget=None, budget=400) — manage context segment (pin, unpin, demote, summarize-request) with policy enforcement",
            ),
        ],
    },
    RegistryEntry {
        name: "magellan",
        module: "grounded_kernel.plugins.magellan",
        purpose: "magellan code index: compiler-grade symbol graph, ICFG callers/callees, blast radius",
        verbs: &[
            (
                "find",
                "find(symbol, path=None, budget=400) — symbol lookup across indexed AST",
            ),
            (
                "refs",
                "refs(symbol, direction='in', symbol_id=None, path=None, budget=400) — callers/callees graph traversal",
            ),
            (
                "navigate",
                "navigate(question, budget=400) — natural language query over call graph",
            ),
            (
                "impact",
                "impact(symbol, depth=3, budget=400) — compute blast radius of symbol changes",
            ),
        ],
    },
    RegistryEntry {
        name: "mirage",
        module: "grounded_kernel.plugins.mirage",
        purpose: "mirage control flow graph: paths, dominance, loops, hotspots, blast zones",
        verbs: &[
            (
                "cfg",
                "cfg(function, budget=400) — extract control flow graph for function",
            ),
            (
                "paths",
                "paths(function, budget=400) — enumerate execution paths through function",
            ),
            (
                "hotspots",
                "hotspots(budget=400) — compute graph hotspots and complexity hubs",
            ),
            (
                "cycles",
                "cycles(budget=400) — detect recursive cycles in graph",
            ),
        ],
    },
    RegistryEntry {
        name: "llmgrep",
        module: "grounded_kernel.plugins.llmgrep",
        purpose: "llmgrep structural & semantic search: symbol references, facts, concepts",
        verbs: &[(
            "search",
            "search(query, mode='symbols', budget=400) — structural/semantic search over code index",
        )],
    },
    RegistryEntry {
        name: "splice",
        module: "grounded_kernel.plugins.splice",
        purpose: "splice span-safe refactoring: graph-backed patching, rename, code suggestions",
        verbs: &[(
            "patch",
            "patch(file, symbol, patch_file, dry_run=True, budget=400) — span-safe graph patch",
        )],
    },
    RegistryEntry {
        name: "memoria",
        module: "grounded_kernel.plugins.memoria",
        purpose: "memoria certified bridge: exact arithmetic, cortex-gated memory, floor-gated recall",
        verbs: &[
            (
                "calc",
                "calc(expression, budget=400) — certified exact answer or honest abstain (stateless)",
            ),
            (
                "memorize",
                "memorize(claim, budget=300) — cortex-gated admission into the persistent store",
            ),
            (
                "recollect",
                "recollect(query, budget=300) — recall with 0.80 score floor; abstains below it",
            ),
            (
                "solve",
                "solve(equation, budget=300) — symbolic linear equation solver with Cortex certification (stateless)",
            ),
            (
                "check_invariants",
                "check_invariants(trace, budget=300) — validate Rust borrow & C++ RAII traces with Cortex validator (stateless)",
            ),
        ],
    },
    RegistryEntry {
        name: "web",
        module: "grounded_kernel.plugins.web",
        purpose: "web online research: search HTML endpoint, fetch and extract readable page text",
        verbs: &[
            (
                "search",
                "search(query, budget=500) — search web via HTML endpoint -> top 5 {title, url, snippet}",
            ),
            (
                "fetch",
                "fetch(url, budget=800) — fetch web page, extract readable text, strip scripts/styles -> {url, title, text}",
            ),
        ],
    },
    RegistryEntry {
        name: "repomap",
        module: "grounded_kernel.plugins.repomap",
        purpose: "repomap codebase onboarding: detect languages, manifests, build/test layout, and verify command",
        verbs: &[
            (
                "map_repo",
                "map_repo(path: str, budget: int = 800) -> structured onboarding map",
            ),
            (
                "discover_calibration_pairs",
                "discover_calibration_pairs(path: str = '.', kernel_patterns: list = None, limit: int = 50, budget: int = 800) -> candidate known-good/known-bad calibration pairs",
            ),
        ],
    },
    RegistryEntry {
        name: "scaffold",
        module: "grounded_kernel.plugins.scaffold",
        purpose: "scaffold new codebase with manifest, git init, fail-first test, and registry entry",
        verbs: &[(
            "scaffold",
            "scaffold(name: str, path: str, lang: str = 'python', verify_cmd: str = None, purpose: str = None) -> proof",
        )],
    },
    RegistryEntry {
        name: "gitops",
        module: "grounded_kernel.plugins.gitops",
        purpose: "gitops receipted repository inspection and guarded mutations",
        verbs: &[
            (
                "git_status",
                "git_status(path: str = '.') -> porcelain status with branch info",
            ),
            (
                "git_diff",
                "git_diff(path: str = '.', staged: bool = False) -> git diff output",
            ),
            (
                "git_log",
                "git_log(path: str = '.', limit: int = 10) -> commit log history",
            ),
            (
                "git_commit",
                "git_commit(path: str = '.', message: str = '', files: list = None) -> guarded commit with proof",
            ),
        ],
    },
    RegistryEntry {
        name: "ci",
        module: "grounded_kernel.plugins.ci",
        purpose: "ci gate runner with compact digest and failure signatures",
        verbs: &[(
            "ci",
            "ci(path: str = None, verify_cmd: str = None) -> compact gate digest with failure signatures",
        )],
    },
];

/// Public alias for the sidecar/bridge config used by [`PluginManager`].
pub type BridgeSettings = BridgeConfig;

/// Look up one static registry entry.
pub fn registry_entry(name: &str) -> Option<&'static RegistryEntry> {
    REGISTRY.iter().find(|entry| entry.name == name)
}

/// Sorted registered plugin names (matches oracle unknown-plugin message).
pub fn registered_plugin_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = REGISTRY.iter().map(|entry| entry.name).collect();
    names.sort_unstable();
    names
}

/// Exact oracle `UnknownVerbError` message for an unregistered plugin name.
pub fn unknown_plugin_message(name: &str) -> String {
    let known = registered_plugin_names().join(", ");
    format!(
        "Unknown plugin {}. Registered plugins: {known}",
        python_repr(name)
    )
}

/// Exact oracle `UnknownVerbError` message for an unknown verb on a loaded
/// plugin, in module `VERBS` insertion order.
pub fn unknown_verb_message(plugin: &str, verb: &str, verbs: &Map<String, Value>) -> String {
    let usage = verbs
        .values()
        .map(|line| format!("  {}", line.as_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Unknown verb {} on plugin {}.\nValid plugin verbs:\n{usage}",
        python_repr(verb),
        python_repr(plugin)
    )
}

impl RegistryEntry {
    /// Ordered `VERBS` object for this entry.
    pub fn verbs_value(&self) -> Value {
        let mut map = Map::new();
        for (verb, usage) in self.verbs {
            map.insert((*verb).to_string(), Value::String((*usage).to_string()));
        }
        Value::Object(map)
    }

    pub fn has_verb(&self, verb: &str) -> bool {
        self.verbs.iter().any(|(name, _)| *name == verb)
    }
}

/// Lazy per-session plugin handle state.
#[derive(Clone, Debug)]
pub struct PluginHandle {
    pub name: String,
    pub module_path: String,
    /// Module's own `manifest()` dict once loaded.
    pub manifest: Option<Map<String, Value>>,
    /// Module's own `VERBS` dict once loaded.
    pub verbs: Option<Map<String, Value>>,
    pub loaded: bool,
    pub quarantined: bool,
    pub quarantine_reason: Option<String>,
}

impl PluginHandle {
    fn new(entry: &RegistryEntry) -> Self {
        Self {
            name: entry.name.to_string(),
            module_path: entry.module.to_string(),
            manifest: None,
            verbs: None,
            loaded: false,
            quarantined: false,
            quarantine_reason: None,
        }
    }

    /// Oracle `handle.manifest` property: module manifest when loaded, else
    /// the registry line `{"name": ..., "purpose": ...}`.
    pub fn manifest_view(&self, registry_purpose: &str) -> Value {
        match &self.manifest {
            Some(manifest) => Value::Object(manifest.clone()),
            None => {
                let mut map = Map::new();
                map.insert("name".to_string(), Value::String(self.name.clone()));
                map.insert(
                    "purpose".to_string(),
                    Value::String(registry_purpose.to_string()),
                );
                Value::Object(map)
            }
        }
    }

    /// Oracle `handle.verbs` property (empty object when never loaded).
    pub fn verbs_view(&self) -> Value {
        match &self.verbs {
            Some(verbs) => Value::Object(verbs.clone()),
            None => Value::Object(Map::new()),
        }
    }

    /// Oracle `repr(handle)`.
    pub fn repr_string(&self) -> String {
        let state = if self.quarantined {
            "quarantined"
        } else if self.loaded {
            "loaded"
        } else {
            "at rest"
        };
        format!("<PluginHandle {} ({state})>", self.name)
    }
}

/// Quarantine refusal payload (key order exact per `PARITY_CONTRACT.md` §10).
pub fn quarantine_payload(plugin: &str, verb: &str, reason: &str) -> Value {
    let mut map = Map::new();
    map.insert("plugin".to_string(), Value::String(plugin.to_string()));
    map.insert("verb".to_string(), Value::String(verb.to_string()));
    map.insert("quarantined".to_string(), Value::Bool(true));
    map.insert(
        "error".to_string(),
        Value::String(format!(
            "plugin {} is quarantined; its results are not served. This is an honest refusal, not a plugin answer.",
            python_repr(plugin)
        )),
    );
    map.insert(
        "original_failure".to_string(),
        Value::String(reason.to_string()),
    );
    map.insert(
        "guidance".to_string(),
        Value::String(
            "quarantine is not deletion: fix the plugin module and re-register it (k.plugins.register(...)) to lift the quarantine. Do not work around it by calling the plugin's underlying tools blindly."
                .to_string(),
        ),
    );
    Value::Object(map)
}

/// Build the quarantine refusal `Response` through core `make_response`.
pub fn build_quarantine_response(
    session: &SessionContext,
    plugin: &str,
    verb: &str,
    reason: &str,
) -> Response {
    let verb_name = format!("{plugin}.{verb}");
    make_response(
        verb_name,
        quarantine_payload(plugin, verb, reason),
        Vec::new(),
        session.dbs(),
        session.git_head.clone(),
        300,
    )
}

enum LoadOutcome {
    Ready,
    Quarantined,
    ProtocolError(String),
    Rpc(RpcError),
}

enum ManifestStatus {
    Loaded {
        manifest: Map<String, Value>,
        verbs: Map<String, Value>,
    },
    Quarantined(String),
}

enum ParsedInvoke {
    Quarantined(String),
    Response {
        verb_name: String,
        payload: Value,
        receipts: Vec<CommandReceipt>,
        budget: i64,
    },
}

enum InvokeParseError {
    Protocol(String),
    ReceiptNotIssued,
}

/// Owns the embedded registry, per-plugin handle state, and the lazy bridge.
pub struct PluginManager {
    session: SessionContext,
    config: BridgeConfig,
    bridge: Option<Bridge>,
    handles: BTreeMap<String, PluginHandle>,
}

impl PluginManager {
    /// Construct using the default repo sidecar paths and the supplied session
    /// environment (already scrubbed per `PARITY_CONTRACT.md` §3.2).
    pub fn new(session: SessionContext, environment: HashMap<String, String>) -> Self {
        let config = BridgeConfig::default_for(&session.workspace, environment);
        Self::with_bridge_config(session, config)
    }

    /// Construct with an explicit bridge configuration (custom interpreter,
    /// sidecar path, or policy for tests/embedding).
    pub fn with_bridge_config(session: SessionContext, config: BridgeConfig) -> Self {
        Self {
            session,
            config,
            bridge: None,
            handles: BTreeMap::new(),
        }
    }

    pub fn session(&self) -> &SessionContext {
        &self.session
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    /// Mutable configuration before the bridge is first spawned (policy
    /// overrides, test interpreter paths). Changes after spawn affect only
    /// future sessions.
    pub fn config_mut(&mut self) -> &mut BridgeConfig {
        &mut self.config
    }

    pub fn bridge_is_spawned(&self) -> bool {
        self.bridge.as_ref().is_some_and(Bridge::is_spawned)
    }

    pub fn sidecar_pid(&self) -> Option<u32> {
        self.bridge.as_ref().and_then(Bridge::sidecar_pid)
    }

    pub fn stderr_tail(&self) -> String {
        self.bridge
            .as_ref()
            .map(Bridge::stderr_tail)
            .unwrap_or_default()
    }

    /// Teardown: sends `shutdown` if a sidecar was spawned, reaps it, and
    /// prevents any further auto-start.
    pub fn shutdown(&mut self) {
        if let Some(bridge) = self.bridge.as_mut() {
            bridge.shutdown();
        }
    }

    /// At-rest/quarantined plugin listing, sorted by name.
    pub fn listing(&self) -> Map<String, Value> {
        let mut entries: Vec<&RegistryEntry> = REGISTRY.iter().collect();
        entries.sort_by_key(|entry| entry.name);
        let mut out = Map::new();
        for entry in entries {
            let value = match self.handles.get(entry.name) {
                Some(handle) if handle.quarantined => format!(
                    "{} — QUARANTINED ({})",
                    entry.name,
                    handle.quarantine_reason.as_deref().unwrap_or("")
                ),
                _ => format!("{} — {}", entry.name, entry.purpose),
            };
            out.insert(entry.name.to_string(), Value::String(value));
        }
        out
    }

    /// `list_plugins` payload `{"plugins": listing, "count": 13}` (ordered).
    pub fn list_plugins_payload(&self) -> Value {
        let listing = self.listing();
        let count = listing.len();
        let mut map = Map::new();
        map.insert("plugins".to_string(), Value::Object(listing));
        map.insert("count".to_string(), Value::from(count));
        Value::Object(map)
    }

    pub fn handle(&self, plugin: &str) -> Option<&PluginHandle> {
        self.handles.get(plugin)
    }

    /// Which registered plugin declares this flat verb name, without loading
    /// any module. `None` when unclaimed or ambiguous.
    pub fn find_verb_owner(&self, verb_name: &str) -> Option<String> {
        let owners: Vec<&str> = REGISTRY
            .iter()
            .filter(|entry| entry.has_verb(verb_name))
            .map(|entry| entry.name)
            .collect();
        if owners.len() == 1 {
            Some(owners[0].to_string())
        } else {
            None
        }
    }

    /// Static flat verb map for non-ambiguous plugin verbs whose names are not
    /// core kernel methods, in registry source order.
    pub fn all_verbs<F>(&self, is_core_method: F) -> Map<String, Value>
    where
        F: Fn(&str) -> bool,
    {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in &REGISTRY {
            for (verb, _) in entry.verbs {
                *counts.entry(*verb).or_insert(0) += 1;
            }
        }
        let mut out = Map::new();
        for entry in &REGISTRY {
            for (verb, usage) in entry.verbs {
                if counts.get(verb).copied().unwrap_or(0) == 1 && !is_core_method(verb) {
                    out.insert((*verb).to_string(), Value::String((*usage).to_string()));
                }
            }
        }
        out
    }

    /// Convenience wrapper for kernels that expose an explicit core method
    /// name list.
    pub fn all_verbs_excluding(&self, core_method_names: &[&str]) -> Map<String, Value> {
        self.all_verbs(|verb| core_method_names.contains(&verb))
    }

    fn ensure_bridge(&mut self) -> &mut Bridge {
        if self.bridge.is_none() {
            self.bridge = Some(Bridge::new(self.config.clone()));
        }
        match self.bridge.as_mut() {
            Some(bridge) => bridge,
            None => unreachable!("bridge was just initialized"),
        }
    }

    fn quarantine_refusal(&self, plugin: &str, verb: &str) -> Response {
        let reason = self
            .handles
            .get(plugin)
            .and_then(|handle| handle.quarantine_reason.clone())
            .unwrap_or_default();
        self.quarantine_refusal_with_reason(plugin, verb, &reason)
    }

    fn quarantine_refusal_with_reason(&self, plugin: &str, verb: &str, reason: &str) -> Response {
        build_quarantine_response(&self.session, plugin, verb, reason)
    }

    fn mark_load_quarantined(&mut self, plugin: &str, reason: &str) {
        if let Some(handle) = self.handles.get_mut(plugin) {
            handle.manifest = None;
            handle.verbs = None;
            handle.loaded = false;
            handle.quarantined = true;
            handle.quarantine_reason = Some(reason.to_string());
        }
    }

    fn mark_invoke_quarantined(&mut self, plugin: &str, reason: &str) {
        if let Some(handle) = self.handles.get_mut(plugin) {
            handle.quarantined = true;
            handle.quarantine_reason = Some(reason.to_string());
        }
    }

    fn parse_manifest_result(
        result: &Value,
        plugin: &str,
    ) -> std::result::Result<ManifestStatus, String> {
        let obj = result
            .as_object()
            .ok_or_else(|| "manifest result must be a JSON object".to_string())?;
        if let Some(returned_plugin) = obj.get("plugin").and_then(Value::as_str) {
            if returned_plugin != plugin {
                return Err(format!(
                    "manifest result plugin mismatch: expected '{plugin}', got '{returned_plugin}'"
                ));
            }
        }
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| "manifest result missing string status".to_string())?;
        match status {
            "loaded" => {
                let manifest = obj
                    .get("manifest")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or_else(|| "loaded manifest result missing object manifest".to_string())?;
                let verbs = obj
                    .get("verbs")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or_else(|| "loaded manifest result missing object verbs".to_string())?;
                Ok(ManifestStatus::Loaded { manifest, verbs })
            }
            "quarantined" => {
                let reason = obj
                    .get("quarantine_reason")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "quarantined manifest result missing string quarantine_reason".to_string()
                    })?;
                Ok(ManifestStatus::Quarantined(reason.to_string()))
            }
            other => Err(format!("unknown manifest status: '{other}'")),
        }
    }

    fn ensure_loaded(&mut self, plugin: &str, entry: &RegistryEntry) -> LoadOutcome {
        if !self.handles.contains_key(plugin) {
            self.handles
                .insert(plugin.to_string(), PluginHandle::new(entry));
        }
        match self.handles.get(plugin) {
            Some(handle) if handle.quarantined => return LoadOutcome::Quarantined,
            Some(handle) if handle.loaded => return LoadOutcome::Ready,
            _ => {}
        }

        let mut params = Map::new();
        params.insert("plugin".to_string(), Value::String(plugin.to_string()));
        params.insert("session".to_string(), self.session.to_value());
        let outcome = {
            let bridge = self.ensure_bridge();
            bridge.manifest(Value::Object(params))
        };
        match outcome {
            Ok(result) => match Self::parse_manifest_result(&result, plugin) {
                Ok(ManifestStatus::Loaded { manifest, verbs }) => {
                    if let Some(handle) = self.handles.get_mut(plugin) {
                        handle.manifest = Some(manifest);
                        handle.verbs = Some(verbs);
                        handle.loaded = true;
                        handle.quarantined = false;
                        handle.quarantine_reason = None;
                    }
                    LoadOutcome::Ready
                }
                Ok(ManifestStatus::Quarantined(reason)) => {
                    self.mark_load_quarantined(plugin, &reason);
                    LoadOutcome::Quarantined
                }
                Err(detail) => {
                    if let Some(bridge) = self.bridge.as_mut() {
                        let _ = bridge.fail_protocol(detail.clone());
                    }
                    let reason = format!("plugin host protocol error: {detail}");
                    self.mark_load_quarantined(plugin, &reason);
                    LoadOutcome::ProtocolError(reason)
                }
            },
            Err(BridgeError::Protocol(detail)) => {
                let reason = format!("plugin host protocol error: {detail}");
                self.mark_load_quarantined(plugin, &reason);
                LoadOutcome::ProtocolError(reason)
            }
            Err(BridgeError::Rpc(rpc)) => LoadOutcome::Rpc(rpc),
        }
    }

    fn manifest_value(entry: &RegistryEntry, handle: &PluginHandle) -> Value {
        let mut map = Map::new();
        map.insert("name".to_string(), Value::String(entry.name.to_string()));
        map.insert(
            "registry_purpose".to_string(),
            Value::String(entry.purpose.to_string()),
        );
        map.insert("registry_verbs".to_string(), entry.verbs_value());
        map.insert("manifest".to_string(), handle.manifest_view(entry.purpose));
        map.insert("verbs".to_string(), handle.verbs_view());
        map.insert("loaded".to_string(), Value::Bool(handle.loaded));
        map.insert("quarantined".to_string(), Value::Bool(handle.quarantined));
        map.insert(
            "quarantine_reason".to_string(),
            handle
                .quarantine_reason
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert("repr".to_string(), Value::String(handle.repr_string()));
        Value::Object(map)
    }

    /// `plugin_manifest` op: loads via sidecar on first read and merges
    /// registry fields with handle state exactly like the oracle runner.
    pub fn plugin_manifest(&mut self, plugin: &str) -> Result<Value> {
        let entry = registry_entry(plugin)
            .ok_or_else(|| KernelError::unknown_verb(unknown_plugin_message(plugin)))?;
        match self.ensure_loaded(plugin, entry) {
            LoadOutcome::Ready | LoadOutcome::Quarantined => {
                let handle = self
                    .handles
                    .get(plugin)
                    .ok_or_else(|| KernelError::kernel("plugin handle missing after load"))?;
                Ok(Self::manifest_value(entry, handle))
            }
            LoadOutcome::ProtocolError(reason) => Err(KernelError::Kernel(reason)),
            LoadOutcome::Rpc(rpc) => match rpc.code {
                -32001 => Err(KernelError::unknown_verb(unknown_plugin_message(plugin))),
                -32002 => Err(KernelError::unknown_verb(rpc.message)),
                _ => Err(KernelError::Kernel(rpc.message)),
            },
        }
    }

    fn parse_invoke_result(
        result: &Value,
        plugin: &str,
        verb: &str,
        issued: &[CommandReceipt],
    ) -> std::result::Result<ParsedInvoke, InvokeParseError> {
        let obj = result.as_object().ok_or_else(|| {
            InvokeParseError::Protocol("invoke result must be a JSON object".to_string())
        })?;
        let kind = obj.get("kind").and_then(Value::as_str).ok_or_else(|| {
            InvokeParseError::Protocol("invoke result missing string kind".to_string())
        })?;
        match kind {
            "quarantined" => {
                let failure = obj.get("failure").and_then(Value::as_str).ok_or_else(|| {
                    InvokeParseError::Protocol(
                        "quarantined invoke result missing string failure".to_string(),
                    )
                })?;
                Ok(ParsedInvoke::Quarantined(failure.to_string()))
            }
            "response" => {
                let verb_name = obj
                    .get("verb_name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        InvokeParseError::Protocol(
                            "invoke response result missing string verb_name".to_string(),
                        )
                    })?
                    .to_string();
                let payload = obj.get("payload").cloned().ok_or_else(|| {
                    InvokeParseError::Protocol("invoke response result missing payload".to_string())
                })?;
                if !payload.is_object() {
                    return Ok(ParsedInvoke::Quarantined(format!(
                        "{plugin}.{verb} returned a response with non-object payload (plugin response payloads must be JSON objects)"
                    )));
                }
                let budget = obj.get("budget").and_then(Value::as_i64).ok_or_else(|| {
                    InvokeParseError::Protocol(
                        "invoke response result budget must be an integer".to_string(),
                    )
                })?;
                let receipt_values =
                    obj.get("receipts")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            InvokeParseError::Protocol(
                                "invoke response result receipts must be an array".to_string(),
                            )
                        })?;
                let mut receipts = Vec::with_capacity(receipt_values.len());
                for value in receipt_values {
                    let parsed = match CommandReceipt::from_value(value) {
                        Ok(receipt) => receipt,
                        Err(_) => return Err(InvokeParseError::ReceiptNotIssued),
                    };
                    if !issued.iter().any(|receipt| receipt == &parsed) {
                        return Err(InvokeParseError::ReceiptNotIssued);
                    }
                    receipts.push(parsed);
                }
                Ok(ParsedInvoke::Response {
                    verb_name,
                    payload,
                    receipts,
                    budget,
                })
            }
            other => Err(InvokeParseError::Protocol(format!(
                "unknown invoke result kind: '{other}'"
            ))),
        }
    }

    fn handle_invoke_rpc(&mut self, plugin: &str, verb: &str, rpc: RpcError) -> Result<Response> {
        match rpc.code {
            -32001 => Err(KernelError::unknown_verb(unknown_plugin_message(plugin))),
            -32002 => Err(KernelError::unknown_verb(rpc.message)),
            -32003 => {
                let reason = rpc
                    .data
                    .as_ref()
                    .and_then(Value::as_object)
                    .and_then(|data| data.get("quarantine_reason"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| rpc.message.clone());
                self.mark_invoke_quarantined(plugin, &reason);
                Ok(self.quarantine_refusal_with_reason(plugin, verb, &reason))
            }
            _ => Err(KernelError::Kernel(rpc.message)),
        }
    }

    /// `plugin_invoke` op: ensures load, checks verb membership, invokes the
    /// real plugin through the sidecar, validates issued receipts, and builds
    /// the final `Response` with core `make_response`.
    pub fn plugin_invoke(
        &mut self,
        plugin: &str,
        verb: &str,
        args: Option<&Map<String, Value>>,
        budget: i64,
    ) -> Result<Response> {
        let entry = registry_entry(plugin)
            .ok_or_else(|| KernelError::unknown_verb(unknown_plugin_message(plugin)))?;
        match self.ensure_loaded(plugin, entry) {
            LoadOutcome::Ready => {}
            LoadOutcome::Quarantined => return Ok(self.quarantine_refusal(plugin, verb)),
            LoadOutcome::ProtocolError(_) => return Ok(self.quarantine_refusal(plugin, verb)),
            LoadOutcome::Rpc(rpc) => return self.handle_invoke_rpc(plugin, verb, rpc),
        }

        let verbs_missing = match self.handles.get(plugin).and_then(|h| h.verbs.as_ref()) {
            Some(verbs) if verbs.contains_key(verb) => false,
            Some(verbs) => {
                let message = unknown_verb_message(plugin, verb, verbs);
                return Err(KernelError::unknown_verb(message));
            }
            None => true,
        };
        if verbs_missing {
            return Err(KernelError::unknown_verb(format!(
                "Unknown verb {} on plugin {}.\nValid plugin verbs:\n",
                python_repr(verb),
                python_repr(plugin)
            )));
        }

        let mut params = Map::new();
        params.insert("plugin".to_string(), Value::String(plugin.to_string()));
        params.insert("verb".to_string(), Value::String(verb.to_string()));
        params.insert(
            "verb_name".to_string(),
            Value::String(format!("{plugin}.{verb}")),
        );
        params.insert(
            "args".to_string(),
            Value::Object(args.cloned().unwrap_or_default()),
        );
        params.insert("budget".to_string(), Value::from(budget));
        params.insert("session".to_string(), self.session.to_value());

        let invoke_result = {
            let bridge = self.ensure_bridge();
            bridge.invoke(Value::Object(params))
        };
        let outcome = match invoke_result {
            Ok(outcome) => outcome,
            Err(BridgeError::Protocol(detail)) => {
                let reason = format!("plugin host protocol error: {detail}");
                self.mark_invoke_quarantined(plugin, &reason);
                return Ok(self.quarantine_refusal_with_reason(plugin, verb, &reason));
            }
            Err(BridgeError::Rpc(rpc)) => return self.handle_invoke_rpc(plugin, verb, rpc),
        };

        match Self::parse_invoke_result(&outcome.result, plugin, verb, &outcome.issued) {
            Ok(ParsedInvoke::Quarantined(failure)) => {
                self.mark_invoke_quarantined(plugin, &failure);
                Ok(self.quarantine_refusal_with_reason(plugin, verb, &failure))
            }
            Ok(ParsedInvoke::Response {
                verb_name,
                payload,
                receipts,
                budget,
            }) => Ok(make_response(
                verb_name,
                payload,
                receipts,
                self.session.dbs(),
                self.session.git_head.clone(),
                budget,
            )),
            Err(InvokeParseError::ReceiptNotIssued) => {
                let failure =
                    format!("plugin {plugin}.{verb} returned a receipt not issued by the host");
                self.mark_invoke_quarantined(plugin, &failure);
                Ok(self.quarantine_refusal_with_reason(plugin, verb, &failure))
            }
            Err(InvokeParseError::Protocol(detail)) => {
                if let Some(bridge) = self.bridge.as_mut() {
                    let _ = bridge.fail_protocol(detail.clone());
                }
                let reason = format!("plugin host protocol error: {detail}");
                self.mark_invoke_quarantined(plugin, &reason);
                Ok(self.quarantine_refusal_with_reason(plugin, verb, &reason))
            }
        }
    }
}
