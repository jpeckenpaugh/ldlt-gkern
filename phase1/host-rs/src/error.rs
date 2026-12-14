//! Structured host errors and error-code vocabulary (PROTOCOL.md §7).

use crate::PROTOCOL_VERSION;
use serde_json::{Map, Value};

pub const ERROR_UNKNOWN_VERB: &str = "UNKNOWN_VERB";
pub const ERROR_INVALID_ARGS: &str = "INVALID_ARGS";
pub const ERROR_PATH_NOT_FOUND: &str = "PATH_NOT_FOUND";
pub const ERROR_PATH_OUTSIDE_WORKSPACE: &str = "PATH_OUTSIDE_WORKSPACE";
pub const ERROR_CAPABILITY_DENIED: &str = "CAPABILITY_DENIED";
pub const ERROR_TIMEOUT: &str = "TIMEOUT";
pub const ERROR_LIMIT_EXCEEDED: &str = "LIMIT_EXCEEDED";
pub const ERROR_ADAPTER_ERROR: &str = "ADAPTER_ERROR";
pub const ERROR_PROTOCOL_ERROR: &str = "PROTOCOL_ERROR";
pub const ERROR_UNAVAILABLE: &str = "UNAVAILABLE";
pub const ERROR_CANCELLED: &str = "CANCELLED";

pub const ALL_ERROR_CODES: &[&str] = &[
    ERROR_UNKNOWN_VERB,
    ERROR_INVALID_ARGS,
    ERROR_PATH_NOT_FOUND,
    ERROR_PATH_OUTSIDE_WORKSPACE,
    ERROR_CAPABILITY_DENIED,
    ERROR_TIMEOUT,
    ERROR_LIMIT_EXCEEDED,
    ERROR_ADAPTER_ERROR,
    ERROR_PROTOCOL_ERROR,
    ERROR_UNAVAILABLE,
    ERROR_CANCELLED,
];

pub fn is_valid_error_code(code: &str) -> bool {
    ALL_ERROR_CODES.contains(&code)
}

#[derive(Clone, Debug)]
pub struct HostError {
    pub code: String,
    pub message: String,
    pub target: Option<String>,
    pub details: Option<Value>,
}

impl HostError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let mut message = message.into();
        if message.is_empty() {
            message = code.clone();
        }
        HostError {
            code,
            message,
            target: None,
            details: None,
        }
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("code".into(), Value::String(self.code.clone()));
        m.insert("message".into(), Value::String(self.message.clone()));
        if let Some(t) = &self.target {
            m.insert("target".into(), Value::String(t.clone()));
        }
        if let Some(d) = &self.details {
            m.insert("details".into(), d.clone());
        }
        Value::Object(m)
    }
}

/// Normalize an adapter-supplied `(code, message)` pair: unknown codes map to
/// ADAPTER_ERROR, and a leading `"<CODE>: "` prefix is stripped from message.
pub fn normalize_adapter_error(code: Option<&str>, raw_message: &str) -> HostError {
    let code = match code {
        Some(c) if is_valid_error_code(c) => c.to_string(),
        _ => ERROR_ADAPTER_ERROR.to_string(),
    };
    let prefix = format!("{}: ", code);
    let msg = if let Some(rest) = raw_message.strip_prefix(&prefix) {
        rest.to_string()
    } else {
        raw_message.to_string()
    };
    let msg = if msg.is_empty() {
        raw_message.to_string()
    } else {
        msg
    };
    let msg = if msg.is_empty() { code.clone() } else { msg };
    HostError::new(code, msg)
}

/// Build a compact JSON error envelope (PROTOCOL.md §5).
#[allow(clippy::too_many_arguments)]
pub fn error_envelope(
    adapter_id: &str,
    verb: Option<&str>,
    error: &HostError,
    budget: u64,
    commands: &[Value],
    events: &[Value],
    workspace: &str,
    adapter_info: &Value,
) -> Value {
    let mut m = Map::new();
    m.insert("protocol_version".into(), Value::String(PROTOCOL_VERSION.into()));
    m.insert("adapter_id".into(), Value::String(adapter_id.to_string()));
    m.insert(
        "verb".into(),
        match verb {
            Some(v) => Value::String(v.to_string()),
            None => Value::Null,
        },
    );
    m.insert("ok".into(), Value::Bool(false));
    m.insert("error".into(), error.to_value());
    m.insert("budget".into(), Value::Number(budget.into()));
    m.insert("token_estimate".into(), Value::Number(0.into()));
    m.insert(
        "estimate_method".into(),
        Value::String(crate::budget::ESTIMATE_METHOD.into()),
    );
    m.insert("truncated".into(), Value::Bool(false));
    let mut prov = Map::new();
    prov.insert("commands".into(), Value::Array(commands.to_vec()));
    prov.insert("events".into(), Value::Array(events.to_vec()));
    prov.insert(
        "timestamp".into(),
        Value::String(crate::receipt::now_rfc3339_micros()),
    );
    prov.insert("workspace".into(), Value::String(workspace.to_string()));
    prov.insert("adapter".into(), adapter_info.clone());
    m.insert("provenance".into(), Value::Object(prov));
    Value::Object(m)
}

/// Build a payload envelope (PROTOCOL.md §5), applying budget enforcement
/// before assembly.
pub fn payload_envelope(
    adapter_id: &str,
    verb: &str,
    payload: &mut Value,
    budget: u64,
    commands: &[Value],
    events: &[Value],
    workspace: &str,
    adapter_info: &Value,
) -> Value {
    let truncated = crate::budget::enforce_budget(payload, budget);
    let token_estimate = crate::budget::estimate(payload);
    let ok = !payload
        .as_object()
        .map(|o| o.contains_key("error"))
        .unwrap_or(true);
    let mut m = Map::new();
    m.insert("protocol_version".into(), Value::String(PROTOCOL_VERSION.into()));
    m.insert("adapter_id".into(), Value::String(adapter_id.to_string()));
    m.insert("verb".into(), Value::String(verb.to_string()));
    m.insert("ok".into(), Value::Bool(ok));
    m.insert("payload".into(), payload.clone());
    m.insert("budget".into(), Value::Number(budget.into()));
    m.insert(
        "token_estimate".into(),
        Value::Number(token_estimate.into()),
    );
    m.insert(
        "estimate_method".into(),
        Value::String(crate::budget::ESTIMATE_METHOD.into()),
    );
    m.insert("truncated".into(), Value::Bool(truncated));
    if truncated {
        if let Some(note) = payload
            .as_object()
            .and_then(|o| o.get("truncation_note"))
            .cloned()
        {
            // PROTOCOL.md §5.1 stores truncation_note inside payload; the
            // normative response schema and CASES §1.7 also require the
            // top-level truncation_note when truncated==true. Emit both.
            m.insert("truncation_note".into(), note);
        }
    }
    let mut prov = Map::new();
    prov.insert("commands".into(), Value::Array(commands.to_vec()));
    prov.insert("events".into(), Value::Array(events.to_vec()));
    prov.insert(
        "timestamp".into(),
        Value::String(crate::receipt::now_rfc3339_micros()),
    );
    prov.insert("workspace".into(), Value::String(workspace.to_string()));
    prov.insert("adapter".into(), adapter_info.clone());
    m.insert("provenance".into(), Value::Object(prov));
    Value::Object(m)
}
