//! Core-WASM transport via wasmtime 27 (PROTOCOL.md §3.2).

use crate::error::{
    is_valid_error_code, normalize_adapter_error, HostError, ERROR_ADAPTER_ERROR,
    ERROR_INVALID_ARGS, ERROR_LIMIT_EXCEEDED, ERROR_PROTOCOL_ERROR, ERROR_TIMEOUT,
    ERROR_UNAVAILABLE,
};
use crate::exec::{exec_broker, ExecError, HostContext};
use crate::policy::{Descriptor, Policy};
use crate::receipt::canonical_json;
use crate::PROTOCOL_VERSION;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wasmtime::{
    Caller, Config, Engine, ExternType, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, Trap, TypedFunc,
};

const ALLOWED_IMPORTS: &[&str] = &[
    "gkh_host_exec",
    "gkh_host_handle_len",
    "gkh_host_handle_read",
    "gkh_host_handle_drop",
];

struct WasmState {
    limits: StoreLimits,
    ctx: HostContext,
    handles: HashMap<u32, Vec<u8>>,
    next_handle: u32,
    invoke_deadline: Option<Instant>,
    invoke_timeout_ms: Option<u64>,
    invoke_timeout_fired: bool,
}

impl WasmState {
    fn alloc_handle(&mut self, bytes: Vec<u8>) -> u32 {
        let mut h = self.next_handle.max(1);
        let start = h;
        loop {
            if !self.handles.contains_key(&h) {
                self.handles.insert(h, bytes);
                self.next_handle = h.wrapping_add(1).max(1);
                return h;
            }
            h = h.wrapping_add(1).max(1);
            if h == start {
                return 0;
            }
        }
    }
}

fn guest_memory(caller: &mut Caller<'_, WasmState>) -> Option<Memory> {
    caller.get_export("memory").and_then(|e| e.into_memory())
}

fn error_envelope_handle(caller: &mut Caller<'_, WasmState>, code: &str, message: &str) -> u32 {
    let env = json!({
        "ok": false,
        "error": {"code": code, "message": message}
    });
    let bytes = canonical_json(&env);
    caller.data_mut().alloc_handle(bytes)
}

fn map_wasm_error(err: wasmtime::Error, phase: &str) -> HostError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        match trap {
            Trap::OutOfFuel => {
                return HostError::new(
                    ERROR_LIMIT_EXCEEDED,
                    format!("WASM fuel exhausted during {}", phase),
                );
            }
            Trap::Interrupt => {
                return HostError::new(
                    ERROR_TIMEOUT,
                    format!("WASM wall-clock deadline exceeded during {}", phase),
                );
            }
            Trap::StackOverflow => {
                return HostError::new(
                    ERROR_LIMIT_EXCEEDED,
                    format!("WASM stack overflow during {}", phase),
                );
            }
            other => {
                return HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("WASM trap during {}: {}", phase, other),
                );
            }
        }
    }
    HostError::new(
        ERROR_ADAPTER_ERROR,
        format!("WASM execution error during {}: {}", phase, err),
    )
}

fn parse_packed(packed: u64) -> (u32, u32) {
    (((packed >> 32) & 0xffff_ffff) as u32, (packed & 0xffff_ffff) as u32)
}

pub struct WasmAdapter {
    engine: Engine,
    store: Store<WasmState>,
    instance: Instance,
    ticker_stop: Arc<AtomicBool>,
    ticker_handle: Option<JoinHandle<()>>,
    init_timeout_ms: u64,
    invoke_timeout_ms: u64,
    wasm_fuel: u64,
    max_output_bytes: u64,
    initialized: bool,
    descriptor_id: String,
}

impl WasmAdapter {
    pub fn new(
        descriptor: &Descriptor,
        policy: &Policy,
        verb: Option<String>,
    ) -> Result<WasmAdapter, HostError> {
        let module_path = descriptor.module.as_ref().ok_or_else(|| {
            HostError::new(ERROR_UNAVAILABLE, "wasm descriptor has no module")
        })?;
        let bytes = fs::read(module_path).map_err(|e| {
            HostError::new(
                ERROR_UNAVAILABLE,
                format!("cannot read WASM module '{}': {}", module_path.display(), e),
            )
        })?;
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config)
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("wasm engine: {}", e)))?;
        let module = Module::new(&engine, &bytes)
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("invalid WASM module: {}", e)))?;

        // Import validation: only the four gkh.* functions are permitted.
        for imp in module.imports() {
            let m = imp.module();
            let n = imp.name();
            if m != "gkh" || !ALLOWED_IMPORTS.contains(&n) {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("forbidden WASM import '{}.{}'", m, n),
                ));
            }
            if !matches!(imp.ty(), ExternType::Func(_)) {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("forbidden non-function WASM import '{}.{}'", m, n),
                ));
            }
        }

        let limits = StoreLimitsBuilder::new()
            .memory_size(policy.limits.wasm_memory_bytes as usize)
            .build();
        let state = WasmState {
            limits,
            ctx: HostContext::new(policy.clone(), descriptor.clone(), verb),
            handles: HashMap::new(),
            next_handle: 1,
            invoke_deadline: None,
            invoke_timeout_ms: None,
            invoke_timeout_fired: false,
        };
        let mut store = Store::new(&engine, state);
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(policy.limits.wasm_fuel)
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("set fuel: {}", e)))?;

        let mut linker: Linker<WasmState> = Linker::new(&engine);
        linker
            .func_wrap(
                "gkh",
                "gkh_host_exec",
                |mut caller: Caller<'_, WasmState>, ptr: u32, len: u32| -> u32 {
                    let memory = match guest_memory(&mut caller) {
                        Some(m) => m,
                        None => return 0,
                    };
                    let total = memory.data_size(&caller);
                    let ptr_usize = ptr as usize;
                    let len_usize = len as usize;
                    let end = match ptr_usize.checked_add(len_usize) {
                        Some(e) => e,
                        None => return 0,
                    };
                    if end > total {
                        return 0;
                    }
                    let mut buf = vec![0u8; len_usize];
                    if memory.read(&caller, ptr_usize, &mut buf).is_err() {
                        return 0;
                    }
                    let params: Value = match serde_json::from_slice(&buf) {
                        Ok(v) => v,
                        Err(e) => {
                            return error_envelope_handle(
                                &mut caller,
                                ERROR_INVALID_ARGS,
                                &format!("invalid host/exec params JSON: {}", e),
                            );
                        }
                    };
                    let deadline = caller.data().invoke_deadline;
                    let timeout_ms = caller.data().invoke_timeout_ms;
                    let result = {
                        let state = caller.data_mut();
                        exec_broker(&mut state.ctx, &params, deadline, timeout_ms)
                    };
                    let envelope = match result {
                        Ok(receipt) => json!({"ok": true, "receipt": receipt}),
                        Err(ExecError::Denied(err)) => {
                            json!({"ok": false, "error": {"code": err.code, "message": err.message}})
                        }
                        Err(ExecError::InvokeTimeout(err)) => {
                            caller.data_mut().invoke_timeout_fired = true;
                            json!({"ok": false, "error": {"code": err.code, "message": err.message}})
                        }
                    };
                    let bytes = canonical_json(&envelope);
                    caller.data_mut().alloc_handle(bytes)
                },
            )
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("link gkh_host_exec: {}", e)))?;
        linker
            .func_wrap(
                "gkh",
                "gkh_host_handle_len",
                |caller: Caller<'_, WasmState>, handle: u32| -> u32 {
                    caller
                        .data()
                        .handles
                        .get(&handle)
                        .map(|b| b.len().min(u32::MAX as usize) as u32)
                        .unwrap_or(0)
                },
            )
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("link handle_len: {}", e)))?;
        linker
            .func_wrap(
                "gkh",
                "gkh_host_handle_read",
                |mut caller: Caller<'_, WasmState>,
                 handle: u32,
                 ptr: u32,
                 len: u32|
                 -> u32 {
                    let bytes = match caller.data().handles.get(&handle) {
                        Some(b) => b.clone(),
                        None => return 0,
                    };
                    let n = (len as usize).min(bytes.len());
                    if n == 0 {
                        return 0;
                    }
                    let memory = match guest_memory(&mut caller) {
                        Some(m) => m,
                        None => return 0,
                    };
                    let total = memory.data_size(&caller);
                    let ptr_usize = ptr as usize;
                    let end = match ptr_usize.checked_add(n) {
                        Some(e) => e,
                        None => return 0,
                    };
                    if end > total {
                        return 0;
                    }
                    match memory.write(&mut caller, ptr_usize, &bytes[..n]) {
                        Ok(()) => n as u32,
                        Err(_) => 0,
                    }
                },
            )
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("link handle_read: {}", e)))?;
        linker
            .func_wrap(
                "gkh",
                "gkh_host_handle_drop",
                |mut caller: Caller<'_, WasmState>, handle: u32| {
                    caller.data_mut().handles.remove(&handle);
                },
            )
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("link handle_drop: {}", e)))?;

        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(|e| map_wasm_error(e, "instantiate"))?;

        // Validate required exports.
        if instance
            .get_export(&mut store, "memory")
            .and_then(|e| e.into_memory())
            .is_none()
        {
            return Err(HostError::new(
                ERROR_ADAPTER_ERROR,
                "WASM module missing required 'memory' export",
            ));
        }
        for name in ["alloc", "dealloc", "gkh_manifest", "gkh_init", "gkh_call"] {
            if instance.get_func(&mut store, name).is_none() {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("WASM module missing required export '{}'", name),
                ));
            }
        }

        let ticker_stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&ticker_stop);
        let tick_engine = engine.clone();
        let ticker_handle = thread::spawn(move || loop {
            if stop_clone.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
            if stop_clone.load(Ordering::SeqCst) {
                break;
            }
            tick_engine.increment_epoch();
        });

        Ok(WasmAdapter {
            engine,
            store,
            instance,
            ticker_stop,
            ticker_handle: Some(ticker_handle),
            init_timeout_ms: policy.limits.init_timeout_ms,
            invoke_timeout_ms: policy.limits.invoke_timeout_ms,
            wasm_fuel: policy.limits.wasm_fuel,
            max_output_bytes: policy.limits.max_output_bytes,
            initialized: false,
            descriptor_id: descriptor.id.clone(),
        })
    }

    pub fn ctx(&self) -> &HostContext {
        &self.store.data().ctx
    }

    pub fn ctx_mut(&mut self) -> &mut HostContext {
        &mut self.store.data_mut().ctx
    }

    fn reset_fuel_and_epoch(&mut self, deadline: Instant) -> Result<(), HostError> {
        self.store
            .set_fuel(self.wasm_fuel)
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("set fuel: {}", e)))?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let nanos = remaining.as_nanos();
        let ticks = ((nanos + 9_999_999) / 10_000_000).max(1) as u64;
        self.store.set_epoch_deadline(ticks);
        Ok(())
    }

    fn get_memory(&mut self) -> Result<Memory, HostError> {
        self.instance
            .get_export(&mut self.store, "memory")
            .and_then(|e| e.into_memory())
            .ok_or_else(|| HostError::new(ERROR_ADAPTER_ERROR, "WASM missing 'memory' export"))
    }

    fn get_typed<Params, Results>(&mut self, name: &str) -> Result<TypedFunc<Params, Results>, HostError>
    where
        Params: wasmtime::WasmParams,
        Results: wasmtime::WasmResults,
    {
        self.instance
            .get_typed_func::<Params, Results>(&mut self.store, name)
            .map_err(|e| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("WASM export '{}' signature error: {}", name, e),
                )
            })
    }

    fn dealloc_buffer(&mut self, ptr: u32, len: u32) -> Result<(), HostError> {
        if ptr == 0 && len == 0 {
            return Ok(());
        }
        let dealloc = self.get_typed::<(u32, u32), ()>("dealloc")?;
        dealloc
            .call(&mut self.store, (ptr, len))
            .map_err(|e| map_wasm_error(e, "dealloc"))
    }

    fn read_guest_output(&mut self, ptr: u32, len: u32) -> Result<Vec<u8>, HostError> {
        if len as u64 > self.max_output_bytes {
            return Err(HostError::new(
                ERROR_ADAPTER_ERROR,
                format!(
                    "WASM adapter output length {} exceeds max_output_bytes {}",
                    len, self.max_output_bytes
                ),
            ));
        }
        let memory = self.get_memory()?;
        let total = memory.data_size(&self.store);
        let ptr_usize = ptr as usize;
        let len_usize = len as usize;
        if len_usize == 0 {
            return Ok(Vec::new());
        }
        let end = ptr_usize.checked_add(len_usize).ok_or_else(|| {
            HostError::new(ERROR_ADAPTER_ERROR, "WASM output pointer overflow")
        })?;
        if end > total {
            return Err(HostError::new(
                ERROR_ADAPTER_ERROR,
                format!(
                    "WASM output range {}..{} out of bounds (memory {})",
                    ptr_usize, end, total
                ),
            ));
        }
        let mut buf = vec![0u8; len_usize];
        memory
            .read(&self.store, ptr_usize, &mut buf)
            .map_err(|e| HostError::new(ERROR_ADAPTER_ERROR, format!("WASM memory read: {}", e)))?;
        Ok(buf)
    }

    fn call_wasm(
        &mut self,
        func_name: &str,
        input: Option<&[u8]>,
        deadline: Instant,
    ) -> Result<Vec<u8>, HostError> {
        self.reset_fuel_and_epoch(deadline)?;
        let mut req_alloc: Option<(u32, u32)> = None;
        if let Some(bytes) = input {
            if bytes.len() > u32::MAX as usize {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "request too large for WASM guest",
                ));
            }
            let alloc = self.get_typed::<u32, u32>("alloc")?;
            let ptr = alloc
                .call(&mut self.store, bytes.len() as u32)
                .map_err(|e| map_wasm_error(e, "alloc"))?;
            if ptr == 0 {
                return Err(HostError::new(
                    ERROR_LIMIT_EXCEEDED,
                    "WASM alloc returned 0 (guest memory exhausted)",
                ));
            }
            let memory = self.get_memory()?;
            let total = memory.data_size(&self.store);
            let end = (ptr as usize)
                .checked_add(bytes.len())
                .ok_or_else(|| HostError::new(ERROR_ADAPTER_ERROR, "WASM alloc pointer overflow"))?;
            if end > total {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!(
                        "WASM alloc returned out-of-bounds range {}..{} (memory {})",
                        ptr, end, total
                    ),
                ));
            }
            memory.write(&mut self.store, ptr as usize, bytes).map_err(|e| {
                HostError::new(ERROR_ADAPTER_ERROR, format!("WASM memory write: {}", e))
            })?;
            req_alloc = Some((ptr, bytes.len() as u32));
        }

        let call_result: Result<u64, wasmtime::Error> = if func_name == "gkh_manifest" {
            let func = self.get_typed::<(), u64>("gkh_manifest")?;
            func.call(&mut self.store, ())
        } else {
            let func = self.get_typed::<(u32, u32), u64>(func_name)?;
            let (ptr, len) = req_alloc.unwrap_or((0, 0));
            func.call(&mut self.store, (ptr, len))
        };

        let packed = match call_result {
            Ok(p) => p,
            Err(e) => {
                return Err(map_wasm_error(e, func_name));
            }
        };

        let (out_ptr, out_len) = parse_packed(packed);
        let output = self.read_guest_output(out_ptr, out_len)?;
        // Free output buffer first, then request buffer.
        if !(out_ptr == 0 && out_len == 0) {
            self.dealloc_buffer(out_ptr, out_len)?;
        }
        if let Some((rp, rl)) = req_alloc {
            self.dealloc_buffer(rp, rl)?;
        }
        Ok(output)
    }

    fn parse_output_json(bytes: &[u8], phase: &str) -> Result<Value, HostError> {
        let text = std::str::from_utf8(bytes).map_err(|e| {
            HostError::new(
                ERROR_ADAPTER_ERROR,
                format!("WASM {} output is not valid UTF-8: {}", phase, e),
            )
        })?;
        serde_json::from_str(text).map_err(|e| {
            HostError::new(
                ERROR_ADAPTER_ERROR,
                format!("WASM {} output is not valid JSON: {}", phase, e),
            )
        })
    }

    fn begin_phase(&mut self, deadline: Instant, timeout_ms: u64) {
        let state = self.store.data_mut();
        state.invoke_deadline = Some(deadline);
        state.invoke_timeout_ms = Some(timeout_ms);
        state.invoke_timeout_fired = false;
    }

    fn end_phase_cleanup(&mut self) {
        let state = self.store.data_mut();
        state.invoke_deadline = None;
        state.invoke_timeout_ms = None;
        state.handles.clear();
    }

    fn timed_out_after_phase(&self, deadline: Instant) -> bool {
        self.store.data().invoke_timeout_fired || Instant::now() >= deadline
    }

    pub fn manifest(&mut self) -> Result<Value, HostError> {
        let deadline = Instant::now() + Duration::from_millis(self.init_timeout_ms);
        self.begin_phase(deadline, self.init_timeout_ms);
        let res = self.call_wasm("gkh_manifest", None, deadline);
        let timed_out = self.timed_out_after_phase(deadline);
        self.end_phase_cleanup();
        if timed_out {
            return Err(HostError::new(
                ERROR_TIMEOUT,
                "WASM manifest timed out",
            ));
        }
        let bytes = res?;
        Self::parse_output_json(&bytes, "gkh_manifest")
    }

    pub fn initialize(&mut self, params: &Value) -> Result<(), HostError> {
        let input = canonical_json(params);
        let deadline = Instant::now() + Duration::from_millis(self.init_timeout_ms);
        self.begin_phase(deadline, self.init_timeout_ms);
        let res = self.call_wasm("gkh_init", Some(&input), deadline);
        let timed_out = self.timed_out_after_phase(deadline);
        self.end_phase_cleanup();
        if timed_out {
            return Err(HostError::new(ERROR_TIMEOUT, "WASM initialize timed out"));
        }
        let bytes = res?;
        let out = Self::parse_output_json(&bytes, "gkh_init")?;
        let obj = out.as_object().ok_or_else(|| {
            HostError::new(
                ERROR_ADAPTER_ERROR,
                "gkh_init output must be a JSON object",
            )
        })?;
        let ok = obj.get("ok").and_then(|v| v.as_bool()).ok_or_else(|| {
            HostError::new(ERROR_ADAPTER_ERROR, "gkh_init output missing boolean 'ok'")
        })?;
        if ok {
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
            if aid != self.descriptor_id {
                return Err(HostError::new(
                    ERROR_PROTOCOL_ERROR,
                    format!(
                        "initialize returned adapter_id '{}', expected '{}'",
                        aid, self.descriptor_id
                    ),
                ));
            }
            self.initialized = true;
            Ok(())
        } else {
            let err = obj.get("error").and_then(|v| v.as_object()).ok_or_else(|| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "gkh_init error output missing 'error' object",
                )
            })?;
            let code = err.get("code").and_then(|v| v.as_str()).ok_or_else(|| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "gkh_init error missing string 'code'",
                )
            })?;
            if !is_valid_error_code(code) {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("gkh_init returned unknown error code '{}'", code),
                ));
            }
            let message = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let mut e = normalize_adapter_error(Some(code), message);
            if let Some(t) = err.get("target").and_then(|v| v.as_str()) {
                e.target = Some(t.to_string());
            }
            Err(e)
        }
    }

    pub fn invoke(&mut self, req: &Value) -> Result<Value, HostError> {
        let input = canonical_json(req);
        let deadline = Instant::now() + Duration::from_millis(self.invoke_timeout_ms);
        self.begin_phase(deadline, self.invoke_timeout_ms);
        let res = self.call_wasm("gkh_call", Some(&input), deadline);
        let timed_out = self.timed_out_after_phase(deadline);
        self.end_phase_cleanup();
        if timed_out {
            return Err(HostError::new(ERROR_TIMEOUT, "WASM invoke timed out"));
        }
        let bytes = res?;
        let out = Self::parse_output_json(&bytes, "gkh_call")?;
        let obj = out.as_object().ok_or_else(|| {
            HostError::new(
                ERROR_ADAPTER_ERROR,
                "gkh_call output must be a JSON object",
            )
        })?;
        let ok = obj.get("ok").and_then(|v| v.as_bool()).ok_or_else(|| {
            HostError::new(ERROR_ADAPTER_ERROR, "gkh_call output missing boolean 'ok'")
        })?;
        if ok {
            let payload = obj.get("payload").and_then(|v| v.as_object()).ok_or_else(|| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "gkh_call ok:true output must contain object 'payload'",
                )
            })?;
            Ok(Value::Object(payload.clone()))
        } else {
            let err = obj.get("error").and_then(|v| v.as_object()).ok_or_else(|| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "gkh_call ok:false output missing 'error' object",
                )
            })?;
            let code = err.get("code").and_then(|v| v.as_str()).ok_or_else(|| {
                HostError::new(
                    ERROR_ADAPTER_ERROR,
                    "gkh_call error missing string 'code'",
                )
            })?;
            if !is_valid_error_code(code) {
                return Err(HostError::new(
                    ERROR_ADAPTER_ERROR,
                    format!("gkh_call returned unknown error code '{}'", code),
                ));
            }
            let message = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let mut e = normalize_adapter_error(Some(code), message);
            if let Some(t) = err.get("target").and_then(|v| v.as_str()) {
                e.target = Some(t.to_string());
            }
            if let Some(d) = err.get("details").and_then(|v| v.as_object()) {
                e.details = Some(Value::Object(d.clone()));
            }
            Err(e)
        }
    }

    pub fn health(&self) -> Result<Value, HostError> {
        if !self.initialized {
            return Err(HostError::new(
                ERROR_PROTOCOL_ERROR,
                "health called before successful gkh_init",
            ));
        }
        let mut m = Map::new();
        m.insert("ok".into(), Value::Bool(true));
        m.insert("adapter_id".into(), Value::String(self.descriptor_id.clone()));
        Ok(Value::Object(m))
    }

    /// Stop ticker and measure drop/shutdown interval (WASM has no guest
    /// shutdown call; host just drops the instance/store).
    pub fn shutdown(&mut self) -> Duration {
        let start = Instant::now();
        self.ticker_stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.ticker_handle.take() {
            let _ = h.join();
        }
        let _ = &self.engine;
        start.elapsed()
    }
}

impl Drop for WasmAdapter {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.ticker_handle.take() {
            let _ = h.join();
        }
    }
}
