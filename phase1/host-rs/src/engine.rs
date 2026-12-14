//! High-level host lifecycle: discover, invoke, bench.

use crate::error::{
    error_envelope, payload_envelope, HostError, ERROR_CAPABILITY_DENIED, ERROR_PROTOCOL_ERROR,
    ERROR_UNKNOWN_VERB,
};
use crate::exec::HostContext;
use crate::policy::{
    build_discovery_catalog, validate_and_prepare_args, validate_manifest, Descriptor,
    ManifestInfo, Policy,
};
use crate::sidecar::SidecarClient;
use crate::wasm::WasmAdapter;
use crate::PROTOCOL_VERSION;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const DEFAULT_BUDGET: u64 = 400;

enum Transport {
    Sidecar {
        client: SidecarClient,
        ctx: HostContext,
    },
    Wasm(WasmAdapter),
}

/// A live adapter session (one sidecar process or one WASM instance).
pub struct AdapterSession {
    pub descriptor: Descriptor,
    pub policy: Policy,
    pub manifest: Option<ManifestInfo>,
    transport: Transport,
}

impl AdapterSession {
    pub fn start(
        descriptor: Descriptor,
        policy: Policy,
        verb_ctx: Option<String>,
    ) -> Result<AdapterSession, HostError> {
        if descriptor.kind == "sidecar" {
            let client = SidecarClient::spawn(&descriptor)?;
            let ctx = HostContext::new(policy.clone(), descriptor.clone(), verb_ctx);
            Ok(AdapterSession {
                descriptor,
                policy,
                manifest: None,
                transport: Transport::Sidecar { client, ctx },
            })
        } else {
            let wasm = WasmAdapter::new(&descriptor, &policy, verb_ctx)?;
            Ok(AdapterSession {
                descriptor,
                policy,
                manifest: None,
                transport: Transport::Wasm(wasm),
            })
        }
    }

    pub fn ctx(&self) -> &HostContext {
        match &self.transport {
            Transport::Sidecar { ctx, .. } => ctx,
            Transport::Wasm(w) => w.ctx(),
        }
    }

    pub fn ctx_mut(&mut self) -> &mut HostContext {
        match &mut self.transport {
            Transport::Sidecar { ctx, .. } => ctx,
            Transport::Wasm(w) => w.ctx_mut(),
        }
    }

    pub fn reset_for_invoke(&mut self, verb: &str) {
        self.ctx_mut().reset_for_invoke(verb);
    }

    pub fn manifest_raw(&mut self) -> Result<Value, HostError> {
        match &mut self.transport {
            Transport::Sidecar { client, ctx } => {
                let timeout = ctx.policy.limits.init_timeout_ms;
                client.request("manifest", json!({}), timeout, ctx)
            }
            Transport::Wasm(w) => w.manifest(),
        }
    }

    pub fn initialize(&mut self) -> Result<(), HostError> {
        let params = self.policy.initialize_params();
        match &mut self.transport {
            Transport::Sidecar { client, ctx } => {
                let timeout = ctx.policy.limits.init_timeout_ms;
                let result = client.request("initialize", params, timeout, ctx)?;
                let obj = result.as_object().ok_or_else(|| {
                    HostError::new(ERROR_PROTOCOL_ERROR, "initialize result must be object")
                })?;
                let ok = obj.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if !ok {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        "initialize result did not return ok:true",
                    ));
                }
                let version = obj
                    .get("protocol_version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if version != PROTOCOL_VERSION {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        format!(
                            "initialize returned protocol_version '{}', expected '{}'",
                            version, PROTOCOL_VERSION
                        ),
                    ));
                }
                let aid = obj.get("adapter_id").and_then(|v| v.as_str()).unwrap_or("");
                if aid != self.descriptor.id {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        format!(
                            "initialize returned adapter_id '{}', expected '{}'",
                            aid, self.descriptor.id
                        ),
                    ));
                }
                Ok(())
            }
            Transport::Wasm(w) => w.initialize(&params),
        }
    }

    pub fn health(&mut self) -> Result<Value, HostError> {
        match &mut self.transport {
            Transport::Sidecar { client, ctx } => {
                let timeout = ctx.policy.limits.init_timeout_ms;
                let result = client.request("health", json!({}), timeout, ctx)?;
                let obj = result.as_object().ok_or_else(|| {
                    HostError::new(ERROR_PROTOCOL_ERROR, "health result must be object")
                })?;
                let ok = obj.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if !ok {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        "health result did not return ok:true",
                    ));
                }
                let aid = obj.get("adapter_id").and_then(|v| v.as_str()).unwrap_or("");
                if aid != self.descriptor.id {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        format!(
                            "health returned adapter_id '{}', expected '{}'",
                            aid, self.descriptor.id
                        ),
                    ));
                }
                Ok(result)
            }
            Transport::Wasm(w) => w.health(),
        }
    }

    pub fn invoke_transport(&mut self, req: Value) -> Result<Value, HostError> {
        match &mut self.transport {
            Transport::Sidecar { client, ctx } => {
                let timeout = ctx.policy.limits.invoke_timeout_ms;
                let deadline = Instant::now() + Duration::from_millis(timeout);
                let result = client.request_invoke("invoke", req, deadline, timeout, ctx)?;
                let obj = result.as_object().ok_or_else(|| {
                    HostError::new(ERROR_PROTOCOL_ERROR, "invoke result must be object")
                })?;
                let payload = obj.get("payload").ok_or_else(|| {
                    HostError::new(ERROR_PROTOCOL_ERROR, "invoke result missing 'payload'")
                })?;
                if !payload.is_object() {
                    return Err(HostError::new(
                        ERROR_PROTOCOL_ERROR,
                        "invoke result 'payload' must be an object",
                    ));
                }
                Ok(payload.clone())
            }
            Transport::Wasm(w) => w.invoke(&req),
        }
    }

    pub fn shutdown(&mut self) -> Duration {
        match &mut self.transport {
            Transport::Sidecar { client, ctx } => client.shutdown(ctx),
            Transport::Wasm(w) => w.shutdown(),
        }
    }
}

fn unknown_adapter_info(descriptor: &Descriptor) -> Value {
    json!({
        "id": descriptor.id,
        "language": "unknown",
        "transport": "unknown",
        "kind": descriptor.kind,
    })
}

fn known_adapter_info(manifest: &ManifestInfo, descriptor: &Descriptor) -> Value {
    json!({
        "id": manifest.id,
        "language": manifest.language,
        "transport": manifest.transport,
        "kind": descriptor.kind,
    })
}

fn build_session_error(
    session: &AdapterSession,
    adapter_id: &str,
    verb: Option<&str>,
    error: HostError,
    budget: u64,
    adapter_info: &Value,
) -> Value {
    let ctx = session.ctx();
    let mut error = error;
    if error.target.is_none()
        && matches!(
            error.code.as_str(),
            ERROR_CAPABILITY_DENIED | crate::error::ERROR_PATH_OUTSIDE_WORKSPACE
        )
    {
        if let Some(ev) = ctx.events.last() {
            if let Some(t) = ev.get("target").and_then(|v| v.as_str()) {
                error.target = Some(t.to_string());
            }
        }
    }
    error_envelope(
        adapter_id,
        verb,
        &error,
        budget,
        &ctx.receipts,
        &ctx.events,
        &ctx.policy.workspace_str,
        adapter_info,
    )
}

fn run_discover_inner(
    session: &mut AdapterSession,
    descriptor: &Descriptor,
    policy: &Policy,
    task: Option<&str>,
) -> Value {
    let unknown = unknown_adapter_info(descriptor);
    let raw = match session.manifest_raw() {
        Ok(v) => v,
        Err(e) => {
            return build_session_error(session, &descriptor.id, None, e, DEFAULT_BUDGET, &unknown);
        }
    };
    let manifest = {
        let ctx = session.ctx_mut();
        validate_manifest(&raw, descriptor, policy, &mut ctx.events, "")
    };
    match manifest {
        Ok(m) => build_discovery_catalog(&m, task),
        Err(e) => {
            build_session_error(session, &descriptor.id, None, e, DEFAULT_BUDGET, &unknown)
        }
    }
}

pub fn perform_discover(descriptor: Descriptor, policy: Policy, task: Option<&str>) -> Value {
    let unknown = unknown_adapter_info(&descriptor);
    match AdapterSession::start(descriptor.clone(), policy.clone(), None) {
        Err(e) => error_envelope(
            &descriptor.id,
            None,
            &e,
            DEFAULT_BUDGET,
            &[],
            &[],
            &policy.workspace_str,
            &unknown,
        ),
        Ok(mut session) => {
            let result = run_discover_inner(&mut session, &descriptor, &policy, task);
            session.shutdown();
            result
        }
    }
}

fn execute_initialized_invoke(
    session: &mut AdapterSession,
    manifest: &ManifestInfo,
    policy: &Policy,
    _descriptor: &Descriptor,
    verb: &str,
    args: &Value,
    budget: u64,
    adapter_info: &Value,
) -> Value {
    session.reset_for_invoke(verb);

    if manifest.verb(verb).is_none() {
        return build_session_error(
            session,
            &manifest.id,
            Some(verb),
            HostError::new(
                ERROR_UNKNOWN_VERB,
                format!("verb '{}' is not present in adapter manifest", verb),
            ),
            budget,
            adapter_info,
        );
    }
    if !policy.allowed_verbs.iter().any(|v| v == verb) {
        let message = "verb not allowed by policy";
        session.ctx_mut().push_event("verb", verb, message);
        return build_session_error(
            session,
            &manifest.id,
            Some(verb),
            HostError::new(ERROR_CAPABILITY_DENIED, message).with_target(verb.to_string()),
            budget,
            adapter_info,
        );
    }
    let verb_desc = manifest.verb(verb).unwrap();
    let schema = &verb_desc["input_schema"];
    let prepared = match validate_and_prepare_args(schema, args) {
        Ok(v) => v,
        Err(e) => {
            return build_session_error(session, &manifest.id, Some(verb), e, budget, adapter_info);
        }
    };
    let normalized_args: Value = if verb == "git_status" {
        let raw_path = match prepared.get("path").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                return build_session_error(
                    session,
                    &manifest.id,
                    Some(verb),
                    HostError::new(
                        crate::error::ERROR_INVALID_ARGS,
                        "path must be a non-empty string",
                    ),
                    budget,
                    adapter_info,
                );
            }
        };
        match session.ctx_mut().resolve_path_arg(&raw_path) {
            Ok(canonical) => json!({"path": canonical}),
            Err(e) => {
                return build_session_error(
                    session,
                    &manifest.id,
                    Some(verb),
                    e,
                    budget,
                    adapter_info,
                );
            }
        }
    } else {
        prepared
    };

    let req = json!({
        "protocol_version": PROTOCOL_VERSION,
        "verb": verb,
        "args": normalized_args,
        "budget": budget,
    });
    match session.invoke_transport(req) {
        Ok(mut payload) => {
            let ctx = session.ctx();
            payload_envelope(
                &manifest.id,
                verb,
                &mut payload,
                budget,
                &ctx.receipts,
                &ctx.events,
                &policy.workspace_str,
                adapter_info,
            )
        }
        Err(e) => build_session_error(session, &manifest.id, Some(verb), e, budget, adapter_info),
    }
}

fn run_invoke_inner(
    session: &mut AdapterSession,
    descriptor: &Descriptor,
    policy: &Policy,
    verb: &str,
    args: &Value,
    budget: u64,
) -> Value {
    let unknown = unknown_adapter_info(descriptor);
    let raw = match session.manifest_raw() {
        Ok(v) => v,
        Err(e) => {
            return build_session_error(
                session,
                &descriptor.id,
                Some(verb),
                e,
                budget,
                &unknown,
            );
        }
    };
    let manifest = {
        let ctx = session.ctx_mut();
        validate_manifest(&raw, descriptor, policy, &mut ctx.events, verb)
    };
    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => {
            return build_session_error(
                session,
                &descriptor.id,
                Some(verb),
                e,
                budget,
                &unknown,
            );
        }
    };
    session.manifest = Some(manifest.clone());
    let adapter_info = known_adapter_info(&manifest, descriptor);
    if let Err(e) = session.initialize() {
        return build_session_error(
            session,
            &manifest.id,
            Some(verb),
            e,
            budget,
            &adapter_info,
        );
    }
    execute_initialized_invoke(
        session,
        &manifest,
        policy,
        descriptor,
        verb,
        args,
        budget,
        &adapter_info,
    )
}

pub fn perform_invoke(
    descriptor: Descriptor,
    policy: Policy,
    verb: String,
    args: Value,
    budget: u64,
) -> Value {
    let unknown = unknown_adapter_info(&descriptor);
    match AdapterSession::start(
        descriptor.clone(),
        policy.clone(),
        Some(verb.clone()),
    ) {
        Err(e) => error_envelope(
            &descriptor.id,
            Some(&verb),
            &e,
            budget,
            &[],
            &[],
            &policy.workspace_str,
            &unknown,
        ),
        Ok(mut session) => {
            let result = run_invoke_inner(&mut session, &descriptor, &policy, &verb, &args, budget);
            session.shutdown();
            result
        }
    }
}

fn round3(x: f64) -> f64 {
    let r = (x * 1000.0).round() / 1000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn bench_handshake_error(
    adapter_id: &str,
    verb: &str,
    error: &HostError,
    manifest_ms: f64,
    init_ms: f64,
) -> Value {
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "adapter_id": adapter_id,
        "verb": verb,
        "iterations": 0,
        "error": {"code": error.code, "message": error.message},
        "manifest_ms": round3(manifest_ms),
        "init_ms": round3(init_ms),
        "invoke_ms": [],
    })
}

pub fn perform_bench(
    descriptor: Descriptor,
    policy: Policy,
    verb: String,
    args: Value,
    budget: u64,
    iterations: u64,
) -> Value {
    let start = Instant::now();
    let mut session = match AdapterSession::start(
        descriptor.clone(),
        policy.clone(),
        Some(verb.clone()),
    ) {
        Err(e) => {
            return bench_handshake_error(
                &descriptor.id,
                &verb,
                &e,
                start.elapsed().as_secs_f64() * 1000.0,
                0.0,
            );
        }
        Ok(s) => s,
    };

    let raw = match session.manifest_raw() {
        Ok(v) => v,
        Err(e) => {
            let manifest_ms = start.elapsed().as_secs_f64() * 1000.0;
            session.shutdown();
            return bench_handshake_error(&descriptor.id, &verb, &e, manifest_ms, 0.0);
        }
    };
    let manifest = {
        let ctx = session.ctx_mut();
        validate_manifest(&raw, &descriptor, &policy, &mut ctx.events, &verb)
    };
    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => {
            let manifest_ms = start.elapsed().as_secs_f64() * 1000.0;
            session.shutdown();
            return bench_handshake_error(&descriptor.id, &verb, &e, manifest_ms, 0.0);
        }
    };
    let manifest_ms = round3(start.elapsed().as_secs_f64() * 1000.0);
    session.manifest = Some(manifest.clone());
    let adapter_info = known_adapter_info(&manifest, &descriptor);

    let init_start = Instant::now();
    if let Err(e) = session.initialize() {
        let init_ms = init_start.elapsed().as_secs_f64() * 1000.0;
        session.shutdown();
        return bench_handshake_error(&manifest.id, &verb, &e, manifest_ms, init_ms);
    }
    let init_ms = round3(init_start.elapsed().as_secs_f64() * 1000.0);

    let mut invoke_ms_values: Vec<f64> = Vec::with_capacity(iterations as usize);
    let mut runs: Vec<Value> = Vec::with_capacity(iterations as usize);
    let mut ok_count: u64 = 0;
    for _ in 0..iterations {
        let iter_start = Instant::now();
        let env = execute_initialized_invoke(
            &mut session,
            &manifest,
            &policy,
            &descriptor,
            &verb,
            &args,
            budget,
            &adapter_info,
        );
        let ms = round3(iter_start.elapsed().as_secs_f64() * 1000.0);
        invoke_ms_values.push(ms);
        let obj = env.as_object();
        let ok = obj
            .and_then(|o| o.get("ok"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let truncated = obj
            .and_then(|o| o.get("truncated"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let is_payload = obj.map(|o| o.contains_key("payload")).unwrap_or(false);
        let error_code: Value = if is_payload {
            Value::Null
        } else {
            obj.and_then(|o| o.get("error"))
                .and_then(|e| e.get("code"))
                .and_then(|c| c.as_str())
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::Null)
        };
        if ok {
            ok_count += 1;
        }
        runs.push(json!({
            "invoke_ms": ms,
            "ok": ok,
            "truncated": truncated,
            "error_code": error_code,
        }));
    }

    let shutdown_start = Instant::now();
    session.shutdown();
    let shutdown_ms = round3(shutdown_start.elapsed().as_secs_f64() * 1000.0);

    let n = invoke_ms_values.len();
    let mut sorted = invoke_ms_values.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let min_ms = if n > 0 { sorted[0] } else { 0.0 };
    let max_ms = if n > 0 { sorted[n - 1] } else { 0.0 };
    let total_raw: f64 = invoke_ms_values.iter().sum();
    let mean_raw = if n > 0 { total_raw / n as f64 } else { 0.0 };
    let median_raw = if n == 0 {
        0.0
    } else if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let p95_raw = if n == 0 {
        0.0
    } else {
        let rank = (95 * n + 99) / 100; // ceil(0.95 * n)
        let idx = rank.saturating_sub(1).min(n - 1);
        sorted[idx]
    };
    let summary = json!({
        "min_ms": round3(min_ms),
        "max_ms": round3(max_ms),
        "mean_ms": round3(mean_raw),
        "median_ms": round3(median_raw),
        "p95_ms": round3(p95_raw),
        "total_ms": round3(total_raw),
    });
    let error_count = iterations - ok_count;
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "adapter_id": manifest.id,
        "verb": verb,
        "iterations": iterations,
        "manifest_ms": manifest_ms,
        "init_ms": init_ms,
        "invoke_ms": invoke_ms_values,
        "summary": summary,
        "runs": runs,
        "ok_count": ok_count,
        "error_count": error_count,
        "shutdown_ms": shutdown_ms,
    })
}
