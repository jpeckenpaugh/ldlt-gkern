//! Descriptor, policy, manifest parsing/validation, discovery catalog, and
//! JSON-schema-subset argument validation.

use crate::budget::estimate;
use crate::error::{HostError, ERROR_CAPABILITY_DENIED, ERROR_INVALID_ARGS, ERROR_PROTOCOL_ERROR};
use crate::PROTOCOL_VERSION;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub exec: Vec<String>,
    pub fs_read: Vec<String>,
    pub fs_write: Vec<String>,
    pub network: Vec<String>,
}

impl Permissions {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("exec".into(), string_array(&self.exec));
        m.insert("fs_read".into(), string_array(&self.fs_read));
        m.insert("fs_write".into(), string_array(&self.fs_write));
        m.insert("network".into(), string_array(&self.network));
        Value::Object(m)
    }

    fn get(&self, key: &str) -> Option<&Vec<String>> {
        match key {
            "exec" => Some(&self.exec),
            "fs_read" => Some(&self.fs_read),
            "fs_write" => Some(&self.fs_write),
            "network" => Some(&self.network),
            _ => None,
        }
    }
}

fn string_array(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub init_timeout_ms: u64,
    pub invoke_timeout_ms: u64,
    pub exec_timeout_ms: u64,
    pub max_output_bytes: u64,
    pub wasm_fuel: u64,
    pub wasm_memory_bytes: u64,
}

impl Limits {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("init_timeout_ms".into(), Value::Number(self.init_timeout_ms.into()));
        m.insert("invoke_timeout_ms".into(), Value::Number(self.invoke_timeout_ms.into()));
        m.insert("exec_timeout_ms".into(), Value::Number(self.exec_timeout_ms.into()));
        m.insert(
            "max_output_bytes".into(),
            Value::Number(self.max_output_bytes.into()),
        );
        m.insert("wasm_fuel".into(), Value::Number(self.wasm_fuel.into()));
        m.insert(
            "wasm_memory_bytes".into(),
            Value::Number(self.wasm_memory_bytes.into()),
        );
        Value::Object(m)
    }
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub workspace: PathBuf,
    pub workspace_str: String,
    pub permissions: Permissions,
    pub limits: Limits,
    pub allowed_verbs: Vec<String>,
    pub task_hints: Option<Vec<String>>,
}

impl Policy {
    pub fn initialize_params(&self) -> Value {
        let mut m = Map::new();
        m.insert("protocol_version".into(), Value::String(PROTOCOL_VERSION.into()));
        m.insert("workspace".into(), Value::String(self.workspace_str.clone()));
        m.insert("permissions".into(), self.permissions.to_value());
        m.insert("limits".into(), self.limits.to_value());
        Value::Object(m)
    }
}

#[derive(Clone, Debug)]
pub struct Descriptor {
    pub id: String,
    pub kind: String,
    pub module: Option<PathBuf>,
    pub command: Option<Vec<String>>,
    pub source_paths: Vec<PathBuf>,
    pub dir: PathBuf,
}

pub fn is_valid_adapter_id(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
}

fn as_u64_integer(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(u)
            } else if let Some(i) = n.as_i64() {
                if i >= 0 {
                    Some(i as u64)
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn check_exact_keys(map: &Map<String, Value>, required: &[&str], optional: &[&str], ctx: &str) -> Result<(), String> {
    for k in map.keys() {
        if !required.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            return Err(format!("{}: unknown key '{}'", ctx, k));
        }
    }
    for k in required {
        if !map.contains_key(*k) {
            return Err(format!("{}: missing required key '{}'", ctx, k));
        }
    }
    Ok(())
}

fn parse_string_array(v: &Value, ctx: &str) -> Result<Vec<String>, String> {
    let arr = v.as_array().ok_or_else(|| format!("{}: expected array", ctx))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{}: expected array of strings", ctx))?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_permissions_shape(v: &Value, ctx: &str, require_nonempty_exec_items: bool) -> Result<Permissions, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{}: permissions must be an object", ctx))?;
    check_exact_keys(
        obj,
        &["exec", "fs_read", "fs_write", "network"],
        &[],
        &format!("{}.permissions", ctx),
    )?;
    let exec = parse_string_array(&obj["exec"], &format!("{}.permissions.exec", ctx))?;
    if require_nonempty_exec_items {
        for e in &exec {
            if e.is_empty() {
                return Err(format!("{}.permissions.exec: empty executable name", ctx));
            }
        }
    }
    let fs_read = parse_string_array(&obj["fs_read"], &format!("{}.permissions.fs_read", ctx))?;
    let fs_write = parse_string_array(&obj["fs_write"], &format!("{}.permissions.fs_write", ctx))?;
    let network = parse_string_array(&obj["network"], &format!("{}.permissions.network", ctx))?;
    Ok(Permissions {
        exec,
        fs_read,
        fs_write,
        network,
    })
}

fn resolve_against(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Load and validate an adapter descriptor (CLI input errors -> Err(String)).
pub fn load_descriptor(path: &Path) -> Result<Descriptor, String> {
    let canonical_file = fs::canonicalize(path)
        .map_err(|e| format!("cannot read descriptor '{}': {}", path.display(), e))?;
    let text = fs::read_to_string(&canonical_file)
        .map_err(|e| format!("cannot read descriptor '{}': {}", path.display(), e))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("invalid JSON in descriptor '{}': {}", path.display(), e))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "descriptor: top-level value must be an object".to_string())?;
    check_exact_keys(
        obj,
        &["id", "kind", "source_paths"],
        &["module", "command"],
        "descriptor",
    )?;
    let id = obj["id"]
        .as_str()
        .ok_or_else(|| "descriptor: id must be a string".to_string())?
        .to_string();
    if !is_valid_adapter_id(&id) {
        return Err(format!("descriptor: invalid adapter id '{}'", id));
    }
    let kind = obj["kind"]
        .as_str()
        .ok_or_else(|| "descriptor: kind must be a string".to_string())?
        .to_string();
    if kind != "wasm" && kind != "sidecar" {
        return Err(format!("descriptor: invalid kind '{}'", kind));
    }
    let source_raw = obj["source_paths"]
        .as_array()
        .ok_or_else(|| "descriptor: source_paths must be an array".to_string())?;
    if source_raw.is_empty() {
        return Err("descriptor: source_paths must be non-empty".to_string());
    }
    let mut source_strings = Vec::new();
    for s in source_raw {
        let s = s
            .as_str()
            .ok_or_else(|| "descriptor: source_paths entries must be strings".to_string())?;
        if s.is_empty() {
            return Err("descriptor: source_paths entries must be non-empty".to_string());
        }
        source_strings.push(s.to_string());
    }
    let dir = canonical_file
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/"));
    let mut module = None;
    let mut command = None;
    if kind == "wasm" {
        if obj.contains_key("command") {
            return Err("descriptor: wasm adapter must not have 'command'".to_string());
        }
        let m = obj
            .get("module")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "descriptor: wasm adapter requires string 'module'".to_string())?;
        if m.is_empty() {
            return Err("descriptor: module must be non-empty".to_string());
        }
        module = Some(resolve_against(&dir, m));
    } else {
        if obj.contains_key("module") {
            return Err("descriptor: sidecar adapter must not have 'module'".to_string());
        }
        let arr = obj
            .get("command")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "descriptor: sidecar adapter requires array 'command'".to_string())?;
        if arr.is_empty() {
            return Err("descriptor: command must be non-empty".to_string());
        }
        let mut cmd = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| "descriptor: command entries must be strings".to_string())?;
            if s.is_empty() {
                return Err("descriptor: command entries must be non-empty".to_string());
            }
            if s.contains('/') {
                cmd.push(resolve_against(&dir, s).to_string_lossy().into_owned());
            } else {
                cmd.push(s.to_string());
            }
        }
        command = Some(cmd);
    }
    let source_paths = source_strings
        .iter()
        .map(|s| resolve_against(&dir, s))
        .collect::<Vec<_>>();
    Ok(Descriptor {
        id,
        kind,
        module,
        command,
        source_paths,
        dir,
    })
}

/// Load and validate a policy (CLI/input errors -> Err(String)).
pub fn load_policy(path: &Path) -> Result<Policy, String> {
    let canonical_file =
        fs::canonicalize(path).map_err(|e| format!("cannot read policy '{}': {}", path.display(), e))?;
    let text = fs::read_to_string(&canonical_file)
        .map_err(|e| format!("cannot read policy '{}': {}", path.display(), e))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("invalid JSON in policy '{}': {}", path.display(), e))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "policy: top-level value must be an object".to_string())?;
    check_exact_keys(
        obj,
        &["protocol_version", "workspace", "permissions", "limits", "allowed_verbs"],
        &["task_hints"],
        "policy",
    )?;
    let version = obj["protocol_version"]
        .as_str()
        .ok_or_else(|| "policy: protocol_version must be a string".to_string())?;
    if version != PROTOCOL_VERSION {
        return Err(format!("policy: unsupported protocol_version '{}'", version));
    }
    let ws_raw = obj["workspace"]
        .as_str()
        .ok_or_else(|| "policy: workspace must be a string".to_string())?;
    if ws_raw.is_empty() {
        return Err("policy: workspace must be non-empty".to_string());
    }
    let policy_dir = canonical_file
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/"));
    let ws_candidate = resolve_against(&policy_dir, ws_raw);
    let ws_canon = fs::canonicalize(&ws_candidate).map_err(|e| {
        format!(
            "policy: workspace '{}' cannot be canonicalized: {}",
            ws_raw, e
        )
    })?;
    let ws_meta = fs::metadata(&ws_canon)
        .map_err(|e| format!("policy: workspace '{}' metadata error: {}", ws_raw, e))?;
    if !ws_meta.is_dir() {
        return Err(format!("policy: workspace '{}' is not a directory", ws_raw));
    }
    let ws_str = ws_canon
        .to_str()
        .ok_or_else(|| "policy: workspace path is not valid UTF-8".to_string())?
        .to_string();

    let permissions = parse_permissions_shape(&obj["permissions"], "policy", true)?;
    for (key, entries) in [
        ("fs_read", &permissions.fs_read),
        ("fs_write", &permissions.fs_write),
        ("network", &permissions.network),
    ] {
        if !entries.is_empty() {
            return Err(format!(
                "policy: unsupported non-empty '{}' permission in v1",
                key
            ));
        }
    }
    for e in &permissions.exec {
        if e.contains('/') || e.chars().any(|c| c.is_whitespace()) {
            return Err(format!("policy: invalid exec permission '{}'", e));
        }
    }

    let limits_obj = obj["limits"]
        .as_object()
        .ok_or_else(|| "policy: limits must be an object".to_string())?;
    check_exact_keys(
        limits_obj,
        &[
            "init_timeout_ms",
            "invoke_timeout_ms",
            "exec_timeout_ms",
            "max_output_bytes",
            "wasm_fuel",
            "wasm_memory_bytes",
        ],
        &[],
        "policy.limits",
    )?;
    let get_limit = |key: &str, min: u64, max: u64| -> Result<u64, String> {
        let raw = &limits_obj[key];
        let n = as_u64_integer(raw)
            .ok_or_else(|| format!("policy.limits.{} must be a positive integer", key))?;
        if n < min || n > max {
            return Err(format!(
                "policy.limits.{} out of range ({}..={})",
                key, min, max
            ));
        }
        Ok(n)
    };
    let limits = Limits {
        init_timeout_ms: get_limit("init_timeout_ms", 1, 60_000)?,
        invoke_timeout_ms: get_limit("invoke_timeout_ms", 1, 600_000)?,
        exec_timeout_ms: get_limit("exec_timeout_ms", 1, 600_000)?,
        max_output_bytes: get_limit("max_output_bytes", 1, 67_108_864)?,
        wasm_fuel: get_limit("wasm_fuel", 1, 10_000_000_000)?,
        wasm_memory_bytes: get_limit("wasm_memory_bytes", 65_536, 1_073_741_824)?,
    };

    let verbs_raw = obj["allowed_verbs"]
        .as_array()
        .ok_or_else(|| "policy: allowed_verbs must be an array".to_string())?;
    if verbs_raw.is_empty() {
        return Err("policy: allowed_verbs must be non-empty".to_string());
    }
    let allowed_verbs = parse_string_array(&obj["allowed_verbs"], "policy.allowed_verbs")?;
    let mut seen = HashSet::new();
    for v in &allowed_verbs {
        if v.is_empty() {
            return Err("policy: allowed_verbs entries must be non-empty".to_string());
        }
        if !seen.insert(v.clone()) {
            return Err(format!("policy: duplicate allowed_verbs entry '{}'", v));
        }
    }
    let task_hints = if let Some(v) = obj.get("task_hints") {
        Some(parse_string_array(v, "policy.task_hints")?)
    } else {
        None
    };

    Ok(Policy {
        workspace: ws_canon,
        workspace_str: ws_str,
        permissions,
        limits,
        allowed_verbs,
        task_hints,
    })
}

// ---------------------------------------------------------------------------
// Manifest validation
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ManifestInfo {
    pub id: String,
    pub language: String,
    pub transport: String,
    pub verbs: Map<String, Value>,
    pub requested_permissions: Permissions,
    pub max_output_bytes: u64,
    pub raw: Value,
}

impl ManifestInfo {
    pub fn verb(&self, name: &str) -> Option<&Value> {
        self.verbs.get(name)
    }
}

pub fn permission_event(permission: &str, target: &str, verb: &str, message: &str) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::String("permission_denied".into()));
    m.insert("permission".into(), Value::String(permission.into()));
    m.insert("target".into(), Value::String(target.into()));
    m.insert("verb".into(), Value::String(verb.into()));
    m.insert("message".into(), Value::String(message.into()));
    Value::Object(m)
}

fn validate_schema_shape(v: &Value, ctx: &str) -> Result<(), String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{}: schema must be an object", ctx))?;
    for k in obj.keys() {
        if ![
            "type",
            "properties",
            "required",
            "additionalProperties",
            "items",
            "enum",
            "minLength",
            "default",
            "description",
        ]
        .contains(&k.as_str())
        {
            return Err(format!("{}: unsupported schema keyword '{}'", ctx, k));
        }
    }
    let ty = obj
        .get("type")
        .and_then(|x| x.as_str())
        .ok_or_else(|| format!("{}: schema requires string 'type'", ctx))?;
    if !["object", "array", "string", "integer", "number", "boolean", "null"].contains(&ty) {
        return Err(format!("{}: invalid schema type '{}'", ctx, ty));
    }
    if let Some(props) = obj.get("properties") {
        let props = props
            .as_object()
            .ok_or_else(|| format!("{}: properties must be an object", ctx))?;
        for (name, sub) in props {
            validate_schema_shape(sub, &format!("{}.properties.{}", ctx, name))?;
        }
    }
    if let Some(req) = obj.get("required") {
        let arr = req
            .as_array()
            .ok_or_else(|| format!("{}: required must be an array", ctx))?;
        for item in arr {
            if !item.is_string() {
                return Err(format!("{}: required entries must be strings", ctx));
            }
        }
    }
    if let Some(ap) = obj.get("additionalProperties") {
        if !ap.is_boolean() {
            return Err(format!("{}: additionalProperties must be boolean", ctx));
        }
    }
    if let Some(items) = obj.get("items") {
        validate_schema_shape(items, &format!("{}.items", ctx))?;
    }
    if let Some(en) = obj.get("enum") {
        if !en.is_array() {
            return Err(format!("{}: enum must be an array", ctx));
        }
    }
    if let Some(ml) = obj.get("minLength") {
        match as_u64_integer(ml) {
            Some(_) => {}
            None => return Err(format!("{}: minLength must be a non-negative integer", ctx)),
        }
    }
    if let Some(desc) = obj.get("description") {
        if !desc.is_string() {
            return Err(format!("{}: description must be a string", ctx));
        }
    }
    Ok(())
}

/// Validate a manifest object against descriptor and policy. Shape/version/id
/// failures map to PROTOCOL_ERROR; permission/limit overreach maps to
/// CAPABILITY_DENIED and records permission_denied events.
pub fn validate_manifest(
    raw: &Value,
    descriptor: &Descriptor,
    policy: &Policy,
    events: &mut Vec<Value>,
    verb_ctx: &str,
) -> Result<ManifestInfo, HostError> {
    let shape_err = |msg: String| {
        HostError::new(ERROR_PROTOCOL_ERROR, format!("invalid manifest: {}", msg))
    };
    let obj = raw
        .as_object()
        .ok_or_else(|| shape_err("top-level value must be an object".into()))?;
    check_exact_keys(
        obj,
        &["protocol_version", "adapter", "verbs", "requested_permissions", "limits"],
        &[],
        "manifest",
    )
    .map_err(shape_err)?;
    let version = obj["protocol_version"]
        .as_str()
        .ok_or_else(|| shape_err("protocol_version must be a string".into()))?;
    if version != PROTOCOL_VERSION {
        return Err(shape_err(format!(
            "unsupported protocol_version '{}'",
            version
        )));
    }
    let adapter = obj["adapter"]
        .as_object()
        .ok_or_else(|| shape_err("adapter must be an object".into()))?;
    check_exact_keys(adapter, &["id", "language", "transport"], &[], "manifest.adapter")
        .map_err(shape_err)?;
    let id = adapter["id"]
        .as_str()
        .ok_or_else(|| shape_err("adapter.id must be a string".into()))?
        .to_string();
    if !is_valid_adapter_id(&id) {
        return Err(shape_err(format!("invalid adapter.id '{}'", id)));
    }
    if id != descriptor.id {
        return Err(shape_err(format!(
            "adapter.id '{}' does not match descriptor id '{}'",
            id, descriptor.id
        )));
    }
    let language = adapter["language"]
        .as_str()
        .ok_or_else(|| shape_err("adapter.language must be a string".into()))?
        .to_string();
    if !["python", "javascript", "rust"].contains(&language.as_str()) {
        return Err(shape_err(format!("invalid adapter.language '{}'", language)));
    }
    let transport = adapter["transport"]
        .as_str()
        .ok_or_else(|| shape_err("adapter.transport must be a string".into()))?
        .to_string();
    if transport != "stdio-jsonrpc" && transport != "wasm-core" {
        return Err(shape_err(format!(
            "invalid adapter.transport '{}'",
            transport
        )));
    }
    if descriptor.kind == "wasm" && transport != "wasm-core" {
        return Err(shape_err(format!(
            "wasm adapter must use transport 'wasm-core', got '{}'",
            transport
        )));
    }
    if descriptor.kind == "sidecar" && transport != "stdio-jsonrpc" {
        return Err(shape_err(format!(
            "sidecar adapter must use transport 'stdio-jsonrpc', got '{}'",
            transport
        )));
    }

    let verbs_raw = obj["verbs"]
        .as_object()
        .ok_or_else(|| shape_err("verbs must be an object".into()))?;
    if verbs_raw.is_empty() {
        return Err(shape_err("verbs must contain at least one verb".into()));
    }
    let mut verbs = Map::new();
    for (vname, vdesc) in verbs_raw {
        let vobj = vdesc
            .as_object()
            .ok_or_else(|| shape_err(format!("verb '{}' must be an object", vname)))?;
        check_exact_keys(
            vobj,
            &[
                "summary",
                "keywords",
                "input_schema",
                "output_schema",
                "required_permissions",
            ],
            &[],
            &format!("verb '{}'", vname),
        )
        .map_err(shape_err)?;
        let summary = vobj["summary"]
            .as_str()
            .ok_or_else(|| shape_err(format!("verb '{}'.summary must be a string", vname)))?;
        if summary.is_empty() {
            return Err(shape_err(format!(
                "verb '{}'.summary must be non-empty",
                vname
            )));
        }
        let keywords = parse_string_array(&vobj["keywords"], &format!("verb '{}'.keywords", vname))
            .map_err(shape_err)?;
        for kw in &keywords {
            if kw.is_empty() {
                return Err(shape_err(format!(
                    "verb '{}'.keywords entries must be non-empty",
                    vname
                )));
            }
        }
        validate_schema_shape(&vobj["input_schema"], &format!("verb '{}'.input_schema", vname))
            .map_err(shape_err)?;
        validate_schema_shape(
            &vobj["output_schema"],
            &format!("verb '{}'.output_schema", vname),
        )
        .map_err(shape_err)?;
        let required_permissions = parse_permissions_shape(
            &vobj["required_permissions"],
            &format!("verb '{}'", vname),
            true,
        )
        .map_err(shape_err)?;
        // Store a normalized clone (same fields; required_permissions validated).
        let mut normalized = vobj.clone();
        normalized.insert(
            "required_permissions".into(),
            required_permissions.to_value(),
        );
        verbs.insert(vname.clone(), Value::Object(normalized));
    }

    let requested_permissions =
        parse_permissions_shape(&obj["requested_permissions"], "manifest", true)
            .map_err(shape_err)?;
    let limits_obj = obj["limits"]
        .as_object()
        .ok_or_else(|| shape_err("limits must be an object".into()))?;
    check_exact_keys(limits_obj, &["max_output_bytes"], &[], "manifest.limits")
        .map_err(shape_err)?;
    let max_output_bytes = as_u64_integer(&limits_obj["max_output_bytes"])
        .ok_or_else(|| shape_err("manifest.limits.max_output_bytes must be a positive integer".into()))?;
    if max_output_bytes == 0 {
        return Err(shape_err(
            "manifest.limits.max_output_bytes must be positive".into(),
        ));
    }

    // --- Policy enforcement (overreach -> CAPABILITY_DENIED + event) ---
    let keys = ["exec", "fs_read", "fs_write", "network"];
    for key in keys {
        let requested = requested_permissions.get(key).unwrap();
        let allowed = policy.permissions.get(key).unwrap();
        let allowed_set: HashSet<&str> = allowed.iter().map(|s| s.as_str()).collect();
        for entry in requested {
            if !allowed_set.contains(entry.as_str()) {
                events.push(permission_event(
                    key,
                    entry,
                    verb_ctx,
                    &format!("manifest requested permission not allowed by policy: {}", key),
                ));
                return Err(HostError::new(
                    ERROR_CAPABILITY_DENIED,
                    format!(
                        "manifest requested {} permission '{}' is not allowed by policy",
                        key, entry
                    ),
                )
                .with_target(entry.clone()));
            }
        }
    }
    // Each verb's required_permissions subset of requested_permissions.
    for (vname, vdesc) in &verbs {
        let vobj = vdesc.as_object().unwrap();
        let req = parse_permissions_shape(&vobj["required_permissions"], "verb", true).unwrap();
        for key in keys {
            let required = req.get(key).unwrap();
            let requested = requested_permissions.get(key).unwrap();
            let requested_set: HashSet<&str> = requested.iter().map(|s| s.as_str()).collect();
            for entry in required {
                if !requested_set.contains(entry.as_str()) {
                    events.push(permission_event(
                        key,
                        entry,
                        verb_ctx,
                        "verb required permission exceeds manifest requested permissions",
                    ));
                    return Err(HostError::new(
                        ERROR_CAPABILITY_DENIED,
                        format!(
                            "verb '{}' requires {} permission '{}' not requested by manifest",
                            vname, key, entry
                        ),
                    )
                    .with_target(entry.clone()));
                }
            }
        }
    }
    if max_output_bytes > policy.limits.max_output_bytes {
        events.push(permission_event(
            "limits",
            "max_output_bytes",
            verb_ctx,
            "manifest max_output_bytes exceeds policy limit",
        ));
        return Err(HostError::new(
            ERROR_CAPABILITY_DENIED,
            format!(
                "manifest limits.max_output_bytes {} exceeds policy limit {}",
                max_output_bytes, policy.limits.max_output_bytes
            ),
        )
        .with_target("max_output_bytes".to_string()));
    }

    Ok(ManifestInfo {
        id,
        language,
        transport,
        verbs,
        requested_permissions,
        max_output_bytes,
        raw: raw.clone(),
    })
}

// ---------------------------------------------------------------------------
// Discovery catalog
// ---------------------------------------------------------------------------

fn task_tokens(text: &str) -> HashSet<String> {
    let lower = text.to_lowercase();
    let mut tokens = HashSet::new();
    let mut cur = String::new();
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            if cur.len() >= 3 {
                tokens.insert(cur.clone());
            }
            cur.clear();
        }
    }
    if !cur.is_empty() && cur.len() >= 3 {
        tokens.insert(cur);
    }
    tokens
}

pub fn build_discovery_catalog(manifest: &ManifestInfo, task: Option<&str>) -> Value {
    // Manifest keys sorted lexicographically.
    let mut keys: Vec<&String> = manifest.verbs.keys().collect();
    keys.sort();

    let selected: Vec<&String> = match task {
        Some(text) => {
            let tokens = task_tokens(text);
            let mut matched = Vec::new();
            for k in &keys {
                let vobj = manifest.verbs.get(*k).unwrap().as_object().unwrap();
                let summary = vobj["summary"].as_str().unwrap_or("").to_lowercase();
                let keywords: Vec<String> = vobj["keywords"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .map(|s| s.to_lowercase())
                            .collect()
                    })
                    .unwrap_or_default();
                let lname = k.to_lowercase();
                let is_match = tokens.iter().any(|tok| {
                    lname.contains(tok.as_str())
                        || summary.contains(tok.as_str())
                        || keywords.iter().any(|kw| kw.contains(tok.as_str()))
                });
                if is_match {
                    matched.push(*k);
                }
            }
            if matched.is_empty() {
                keys.clone()
            } else {
                matched
            }
        }
        None => keys.clone(),
    };

    let mut verb_entries = Vec::new();
    for k in selected {
        let vobj = manifest.verbs.get(k).unwrap().as_object().unwrap();
        let mut entry = Map::new();
        entry.insert("name".into(), Value::String(k.clone()));
        entry.insert("summary".into(), vobj["summary"].clone());
        entry.insert("keywords".into(), vobj["keywords"].clone());
        entry.insert(
            "required_permissions".into(),
            vobj["required_permissions"].clone(),
        );
        entry.insert("input_schema".into(), vobj["input_schema"].clone());
        verb_entries.push(Value::Object(entry));
    }

    let mut base = Map::new();
    base.insert("protocol_version".into(), Value::String(PROTOCOL_VERSION.into()));
    base.insert("adapter_id".into(), Value::String(manifest.id.clone()));
    base.insert("language".into(), Value::String(manifest.language.clone()));
    base.insert("transport".into(), Value::String(manifest.transport.clone()));
    base.insert("verbs".into(), Value::Array(verb_entries));
    base.insert(
        "requested_permissions".into(),
        manifest.requested_permissions.to_value(),
    );
    base.insert("filtered".into(), Value::Bool(task.is_some()));
    base.insert(
        "estimate_method".into(),
        Value::String(crate::budget::ESTIMATE_METHOD.into()),
    );
    let base_value = Value::Object(base.clone());
    let token_estimate = estimate(&base_value);
    base.insert("token_estimate".into(), Value::Number(token_estimate.into()));
    Value::Object(base)
}

// ---------------------------------------------------------------------------
// JSON-schema-subset validation / defaults (verb args)
// ---------------------------------------------------------------------------

pub fn validate_schema_value(schema: &Value, value: &Value, ctx: &str) -> Result<(), String> {
    let obj = schema.as_object().unwrap();
    let ty = obj.get("type").and_then(|x| x.as_str()).unwrap_or("");
    let type_ok = match ty {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => match value {
            Value::Number(n) => {
                n.is_i64()
                    || n.is_u64()
                    || n.as_f64().map_or(false, |f| f.is_finite() && f.fract() == 0.0)
            }
            _ => false,
        },
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    };
    if !type_ok {
        return Err(format!("{}: expected type {}", ctx, ty));
    }
    if let Some(en) = obj.get("enum").and_then(|x| x.as_array()) {
        if !en.iter().any(|e| e == value) {
            return Err(format!("{}: value not in enum", ctx));
        }
    }
    if let Some(s) = value.as_str() {
        if let Some(min_len) = obj.get("minLength").and_then(as_u64_integer) {
            if (s.chars().count() as u64) < min_len {
                return Err(format!("{}: string shorter than minLength {}", ctx, min_len));
            }
        }
    }
    if let Some(arr) = value.as_array() {
        if let Some(items_schema) = obj.get("items") {
            for (i, item) in arr.iter().enumerate() {
                validate_schema_value(items_schema, item, &format!("{}[{}]", ctx, i))?;
            }
        }
    }
    if let Some(map) = value.as_object() {
        let props = obj.get("properties").and_then(|x| x.as_object());
        if let Some(req) = obj.get("required").and_then(|x| x.as_array()) {
            for r in req {
                if let Some(name) = r.as_str() {
                    if !map.contains_key(name) {
                        return Err(format!("{}: missing required property '{}'", ctx, name));
                    }
                }
            }
        }
        for (k, v) in map {
            match props.and_then(|p| p.get(k)) {
                Some(prop_schema) => {
                    validate_schema_value(prop_schema, v, &format!("{}.{}", ctx, k))?
                }
                None => {
                    let additional = obj
                        .get("additionalProperties")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(true);
                    if !additional {
                        return Err(format!("{}: unknown property '{}'", ctx, k));
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn apply_schema_defaults(schema: &Value, value: &mut Value) {
    let obj = match schema.as_object() {
        Some(o) => o,
        None => return,
    };
    if let Some(map) = value.as_object_mut() {
        if let Some(props) = obj.get("properties").and_then(|x| x.as_object()) {
            for (k, prop_schema) in props {
                if !map.contains_key(k) {
                    if let Some(def) = prop_schema.get("default") {
                        map.insert(k.clone(), def.clone());
                    }
                }
                if let Some(existing) = map.get_mut(k) {
                    apply_schema_defaults(prop_schema, existing);
                }
            }
        }
    } else if let Some(arr) = value.as_array_mut() {
        if let Some(items_schema) = obj.get("items") {
            for item in arr.iter_mut() {
                apply_schema_defaults(items_schema, item);
            }
        }
    }
}

pub fn validate_and_prepare_args(schema: &Value, args: &Value) -> Result<Value, HostError> {
    if !args.is_object() {
        return Err(HostError::new(
            ERROR_INVALID_ARGS,
            "args must be a JSON object".to_string(),
        ));
    }
    validate_schema_value(schema, args, "args")
        .map_err(|m| HostError::new(ERROR_INVALID_ARGS, m))?;
    let mut out = args.clone();
    apply_schema_defaults(schema, &mut out);
    validate_schema_value(schema, &out, "args")
        .map_err(|m| HostError::new(ERROR_INVALID_ARGS, m))?;
    Ok(out)
}
