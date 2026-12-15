//! Verdict ledger: append-only, hash-chained, local-first JSONL journal.
//!
//! Direct port of `grounded_kernel/ledger.py` in-scope functions. The kernel
//! boundary is the `LedgerHost` trait so later kernel/scenario implementers can
//! plug in command execution, cwd, dbs, and git head without this module
//! depending on the kernel module.

use crate::error::{KernelError, Result};
use crate::json::{canonical, default_json, now_utc_isoformat, py_truthy, python_str, sha256_hex};
use crate::receipts::{parse_tool_json, CommandReceipt};
use crate::responses::{make_response, Response};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Kernel interface consumed by the ledger functions.
pub trait LedgerHost {
    /// Kernel working directory (absolute workspace path).
    fn cwd(&self) -> &Path;
    /// Path to the atheneum memory DB (exists or not).
    fn atheneum_db(&self) -> &Path;
    /// Kernel git HEAD, if any.
    fn git_head(&self) -> Option<&str>;
    /// Kernel `_dbs()` ordered dict.
    fn dbs(&self) -> Map<String, Value>;
    /// Kernel `_run(argv, receipts)`: execute through `run_command` with the
    /// kernel's cwd/timeout/env and append the receipt to `receipts`.
    fn run(
        &mut self,
        argv: &[String],
        receipts: &mut Vec<CommandReceipt>,
    ) -> Result<CommandReceipt>;
}

/// Hash a `CommandReceipt`: reuse its seal if present, else canonical SHA-256.
pub fn hash_receipt(receipt: &CommandReceipt) -> String {
    if !receipt.sha256.is_empty() {
        return receipt.sha256.clone();
    }
    let value = receipt.to_value();
    sha256_hex(canonical(&value).as_bytes())
}

/// Hash a receipt dict/value exactly like Python `_hash_receipt`:
/// truthy `sha256` wins unchanged (as `str(...)`), else canonical SHA-256 of
/// the dict exactly as supplied (no defaults filled).
pub fn hash_receipt_value(receipt: &Value) -> String {
    if let Value::Object(map) = receipt {
        if let Some(sha) = map.get("sha256") {
            if py_truthy(sha) {
                return python_str(sha);
            }
        }
    }
    sha256_hex(canonical(receipt).as_bytes())
}

/// `_compute_entry_hash`: canonical SHA-256 excluding `entry_hash`,
/// `payload_full`, and `receipts`.
pub fn compute_entry_hash(entry: &Map<String, Value>) -> String {
    let mut filtered = Map::new();
    for (key, value) in entry.iter() {
        if key == "entry_hash" || key == "payload_full" || key == "receipts" {
            continue;
        }
        filtered.insert(key.clone(), value.clone());
    }
    sha256_hex(canonical(&Value::Object(filtered)).as_bytes())
}

pub fn compute_entry_hash_value(entry: &Value) -> Result<String> {
    let obj = entry
        .as_object()
        .ok_or_else(|| KernelError::type_error("entry must be a JSON object"))?;
    Ok(compute_entry_hash(obj))
}

fn ledger_key(session_id: &str) -> String {
    format!("ledger_{session_id}")
}

fn journal_path_for(cwd: &Path, session_id: &str) -> PathBuf {
    cwd.join(".gkh")
        .join("ledger")
        .join(format!("{session_id}.jsonl"))
}

fn corrupt(path: &Path, detail: impl std::fmt::Display) -> KernelError {
    KernelError::LedgerJournalCorrupt(format!(
        "local journal is corrupt: {}: {detail}",
        path.to_string_lossy()
    ))
}

/// Format a `serde_json` parse error with Python `json.JSONDecodeError`-like
/// wording/length (normalized in parity, but its raw length contributes to
/// `token_estimate` identical to the oracle).
fn python_json_error(err: &serde_json::Error) -> String {
    let raw = err.to_string();
    let message = if raw.contains("key must be a string") {
        "Expecting property name enclosed in double quotes"
    } else if raw.contains("expected value") || raw.contains("EOF while parsing a value") {
        "Expecting value"
    } else if raw.contains("trailing characters") {
        "Extra data"
    } else if raw.contains("expected `,`") || raw.contains("expected `]`") {
        "Expecting ',' delimiter"
    } else if raw.contains("expected `:`") {
        "Expecting ':' delimiter"
    } else {
        "Expecting value"
    };
    let line = err.line();
    let column = err.column();
    let char_index = column.saturating_sub(1);
    format!("{message}: line {line} column {column} (char {char_index})")
}

/// A parsed ledger chain (ordered entry objects).
pub type LedgerChain = Vec<Map<String, Value>>;

/// Fetch the ledger chain for a session, local journal first.
pub fn fetch_chain(
    host: &mut dyn LedgerHost,
    session_id: &str,
) -> Result<(LedgerChain, Option<CommandReceipt>)> {
    let journal_path = journal_path_for(host.cwd(), session_id);
    if journal_path.exists() {
        let text = std::fs::read_to_string(&journal_path).map_err(|e| corrupt(&journal_path, e))?;
        let mut chain = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parsed: Value = serde_json::from_str(line)
                .map_err(|e| corrupt(&journal_path, python_json_error(&e)))?;
            let Some(obj) = parsed.as_object() else {
                return Err(corrupt(&journal_path, "journal line is not a JSON object"));
            };
            let mut entry = Map::new();
            for (key, value) in obj.iter() {
                if key == "payload_full" {
                    continue;
                }
                entry.insert(key.clone(), value.clone());
            }
            chain.push(entry);
        }
        return Ok((chain, None));
    }

    if !host.atheneum_db().exists() {
        return Ok((Vec::new(), None));
    }

    let atheneum_db = host.atheneum_db().to_string_lossy().into_owned();
    let argv = vec![
        "atheneum".to_string(),
        "memory-get".to_string(),
        atheneum_db,
        ledger_key(session_id),
        "--scope".to_string(),
        "session".to_string(),
    ];
    let mut ignored = Vec::new();
    let receipt = host.run(&argv, &mut ignored)?;
    if receipt.returncode != 0 {
        return Ok((Vec::new(), Some(receipt)));
    }
    let Some(parsed) = parse_tool_json(&receipt.stdout) else {
        return Ok((Vec::new(), Some(receipt)));
    };
    if !py_truthy(&parsed) {
        return Ok((Vec::new(), Some(receipt)));
    }
    let Some(parsed_obj) = parsed.as_object() else {
        return Ok((Vec::new(), Some(receipt)));
    };
    let items = match parsed_obj.get("items") {
        Some(Value::Array(items)) => items,
        _ => return Ok((Vec::new(), Some(receipt))),
    };
    let Some(first_item) = items.first() else {
        return Ok((Vec::new(), Some(receipt)));
    };
    let Some(item_obj) = first_item.as_object() else {
        return Ok((Vec::new(), Some(receipt)));
    };
    let data_obj = item_obj.get("data").and_then(Value::as_object);
    let content = data_obj
        .and_then(|data| data.get("content"))
        .and_then(Value::as_str);
    let Some(content_str) = content else {
        return Ok((Vec::new(), Some(receipt)));
    };
    if content_str.is_empty() {
        return Ok((Vec::new(), Some(receipt)));
    }
    match serde_json::from_str::<Value>(content_str) {
        Ok(Value::Array(items)) => {
            let mut chain = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Object(obj) => chain.push(obj),
                    _ => return Ok((Vec::new(), Some(receipt))),
                }
            }
            Ok((chain, Some(receipt)))
        }
        Ok(_) | Err(_) => Ok((Vec::new(), Some(receipt))),
    }
}

fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count > limit {
        text.chars().skip(count - limit).collect()
    } else {
        text.to_string()
    }
}

fn respond(
    host: &dyn LedgerHost,
    verb: &str,
    payload: Map<String, Value>,
    receipts: Vec<CommandReceipt>,
    budget: i64,
) -> Response {
    make_response(
        verb,
        Value::Object(payload),
        receipts,
        host.dbs(),
        host.git_head().map(str::to_string),
        budget,
    )
}

/// Append a new entry to the hash-chained ledger for a session.
///
/// Local-first: the journal line and receipt store files are written before
/// the absent-atheneum response is constructed.
pub fn ledger_append(
    host: &mut dyn LedgerHost,
    session_id: &str,
    kind: &str,
    verdict: Option<&str>,
    payload: Value,
    receipts: &[Value],
    budget: i64,
) -> Result<Response> {
    let (mut chain, fetch_receipt) = fetch_chain(host, session_id)?;
    let mut out_receipts: Vec<CommandReceipt> = Vec::new();
    if let Some(receipt) = fetch_receipt {
        out_receipts.push(receipt);
    }

    let (seq, prev_hash) = if chain.is_empty() {
        (0i64, "0".repeat(64))
    } else {
        let last = chain
            .last()
            .ok_or_else(|| KernelError::Value("ledger chain disappeared".to_string()))?;
        let last_seq = last
            .get("sequence")
            .and_then(Value::as_i64)
            .ok_or_else(|| KernelError::Value("ledger entry missing sequence".to_string()))?;
        let prev_hash = last
            .get("entry_hash")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::Value("ledger entry missing entry_hash".to_string()))?
            .to_string();
        (last_seq + 1, prev_hash)
    };

    let receipt_dicts: Vec<Value> = receipts.to_vec();
    let receipt_hashes: Vec<String> = receipt_dicts.iter().map(hash_receipt_value).collect();

    let mut entry = Map::new();
    entry.insert(
        "session_id".to_string(),
        Value::String(session_id.to_string()),
    );
    entry.insert("sequence".to_string(), Value::from(seq));
    entry.insert("timestamp".to_string(), Value::String(now_utc_isoformat()));
    entry.insert("kind".to_string(), Value::String(kind.to_string()));
    entry.insert(
        "verdict".to_string(),
        verdict
            .map(|v| Value::String(v.to_string()))
            .unwrap_or(Value::Null),
    );
    entry.insert("payload".to_string(), payload);
    entry.insert(
        "receipt_hashes".to_string(),
        Value::Array(receipt_hashes.iter().cloned().map(Value::String).collect()),
    );
    entry.insert("prev_hash".to_string(), Value::String(prev_hash));

    let journal_dir = host.cwd().join(".gkh").join("ledger");
    let journal_path = journal_dir.join(format!("{session_id}.jsonl"));
    let journal_path_str = journal_path.to_string_lossy().into_owned();
    let receipts_dir = journal_dir.join("receipts");
    std::fs::create_dir_all(&journal_dir).map_err(|e| KernelError::Kernel(e.to_string()))?;
    std::fs::create_dir_all(&receipts_dir).map_err(|e| KernelError::Kernel(e.to_string()))?;
    for (receipt_dict, receipt_hash) in receipt_dicts.iter().zip(receipt_hashes.iter()) {
        let receipt_file = receipts_dir.join(format!("{receipt_hash}.json"));
        if !receipt_file.exists() {
            std::fs::write(&receipt_file, default_json(receipt_dict).as_bytes())
                .map_err(|e| KernelError::Kernel(e.to_string()))?;
        }
    }

    let full_payload = entry.get("payload").cloned().unwrap_or(Value::Null);
    let payload_str = default_json(&full_payload);
    let payload_chars = payload_str.chars().count();
    if payload_chars > 16_000 {
        let mut digest = Map::new();
        digest.insert(
            "_digest".to_string(),
            Value::String(sha256_hex(payload_str.as_bytes())),
        );
        digest.insert("_bytes".to_string(), Value::from(payload_chars as i64));
        digest.insert(
            "_journal".to_string(),
            Value::String(journal_path_str.clone()),
        );
        entry.insert("payload".to_string(), Value::Object(digest));
    }

    let entry_hash = compute_entry_hash(&entry);
    entry.insert("entry_hash".to_string(), Value::String(entry_hash.clone()));
    chain.push(entry.clone());

    let mut journal_obj = entry.clone();
    journal_obj.insert("payload_full".to_string(), full_payload);
    journal_obj.insert("receipts".to_string(), Value::Array(receipt_dicts.clone()));
    let journal_line = format!("{}\n", default_json(&Value::Object(journal_obj)));
    let mut journal_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&journal_path)
        .map_err(|e| KernelError::Kernel(e.to_string()))?;
    journal_file
        .write_all(journal_line.as_bytes())
        .map_err(|e| KernelError::Kernel(e.to_string()))?;

    if host.atheneum_db().exists() {
        let atheneum_db = host.atheneum_db().to_string_lossy().into_owned();
        let chain_value = Value::Array(
            chain
                .iter()
                .cloned()
                .map(Value::Object)
                .collect::<Vec<Value>>(),
        );
        let argv = vec![
            "atheneum".to_string(),
            "memory-store".to_string(),
            atheneum_db,
            ledger_key(session_id),
            default_json(&chain_value),
            "--scope".to_string(),
            "session".to_string(),
        ];
        let store_receipt = host.run(&argv, &mut out_receipts)?;
        let parsed = parse_tool_json(&store_receipt.stdout);
        if parsed.is_none() || store_receipt.returncode != 0 {
            let mut err_payload = Map::new();
            err_payload.insert("available".to_string(), Value::Bool(true));
            err_payload.insert(
                "error".to_string(),
                Value::String("atheneum CLI failed to store ledger".to_string()),
            );
            err_payload.insert(
                "returncode".to_string(),
                Value::from(store_receipt.returncode),
            );
            err_payload.insert(
                "stderr_tail".to_string(),
                Value::String(tail_chars(&store_receipt.stderr, 300)),
            );
            return Ok(respond(
                host,
                "ledger_append",
                err_payload,
                out_receipts,
                budget,
            ));
        }
    } else {
        let atheneum_db = host.atheneum_db().to_string_lossy().into_owned();
        let mut err_payload = Map::new();
        err_payload.insert("available".to_string(), Value::Bool(false));
        err_payload.insert(
            "reason".to_string(),
            Value::String(format!(
                "no atheneum DB at {atheneum_db}; ledger is unavailable."
            )),
        );
        return Ok(respond(
            host,
            "ledger_append",
            err_payload,
            out_receipts,
            budget,
        ));
    }

    let mut success_payload = Map::new();
    success_payload.insert("available".to_string(), Value::Bool(true));
    success_payload.insert(
        "session_id".to_string(),
        Value::String(session_id.to_string()),
    );
    success_payload.insert("appended".to_string(), Value::Bool(true));
    success_payload.insert("sequence".to_string(), Value::from(seq));
    success_payload.insert("entry_hash".to_string(), Value::String(entry_hash));
    Ok(respond(
        host,
        "ledger_append",
        success_payload,
        out_receipts,
        budget,
    ))
}

/// Verify the integrity of a session's hash-chained ledger.
pub fn ledger_verify(host: &mut dyn LedgerHost, session_id: &str, budget: i64) -> Result<Response> {
    let mut out_receipts: Vec<CommandReceipt> = Vec::new();
    let (chain, receipt) = match fetch_chain(host, session_id) {
        Ok(result) => result,
        Err(KernelError::LedgerJournalCorrupt(message)) => {
            let mut fail_payload = Map::new();
            fail_payload.insert("available".to_string(), Value::Bool(true));
            fail_payload.insert(
                "session_id".to_string(),
                Value::String(session_id.to_string()),
            );
            fail_payload.insert("verdict".to_string(), Value::String("FAIL".to_string()));
            fail_payload.insert("reason".to_string(), Value::String(message));
            return Ok(respond(
                host,
                "ledger_verify",
                fail_payload,
                out_receipts,
                budget,
            ));
        }
        Err(err) => return Err(err),
    };

    if chain.is_empty() && !host.atheneum_db().exists() {
        let atheneum_db = host.atheneum_db().to_string_lossy().into_owned();
        let mut err_payload = Map::new();
        err_payload.insert("available".to_string(), Value::Bool(false));
        err_payload.insert(
            "reason".to_string(),
            Value::String(format!(
                "no atheneum DB at {atheneum_db}; ledger verify is unavailable."
            )),
        );
        return Ok(respond(
            host,
            "ledger_verify",
            err_payload,
            out_receipts,
            budget,
        ));
    }

    if let Some(receipt) = receipt {
        out_receipts.push(receipt.clone());
        if receipt.returncode != 0 && !receipt.stderr.to_lowercase().contains("not found") {
            let mut err_payload = Map::new();
            err_payload.insert("available".to_string(), Value::Bool(true));
            err_payload.insert(
                "error".to_string(),
                Value::String("atheneum CLI failed to fetch ledger".to_string()),
            );
            err_payload.insert(
                "stderr_tail".to_string(),
                Value::String(tail_chars(&receipt.stderr, 300)),
            );
            return Ok(respond(
                host,
                "ledger_verify",
                err_payload,
                out_receipts,
                budget,
            ));
        }
    }

    if chain.is_empty() {
        let mut payload = Map::new();
        payload.insert("available".to_string(), Value::Bool(true));
        payload.insert(
            "session_id".to_string(),
            Value::String(session_id.to_string()),
        );
        payload.insert(
            "verdict".to_string(),
            Value::String("INCONCLUSIVE".to_string()),
        );
        payload.insert(
            "reason".to_string(),
            Value::String("unknown or empty session chain".to_string()),
        );
        return Ok(respond(
            host,
            "ledger_verify",
            payload,
            out_receipts,
            budget,
        ));
    }

    let mut expected_prev = "0".repeat(64);
    for (index, entry) in chain.iter().enumerate() {
        let expected_seq = index as i64;
        let seq_value = entry.get("sequence").cloned().unwrap_or(Value::Null);
        if seq_value.as_i64() != Some(expected_seq) {
            let got = python_str(&seq_value);
            let reason = format!(
                "sequence gap detected at index {index}: expected {expected_seq}, got {got}"
            );
            let mut payload = Map::new();
            payload.insert("available".to_string(), Value::Bool(true));
            payload.insert(
                "session_id".to_string(),
                Value::String(session_id.to_string()),
            );
            payload.insert("verdict".to_string(), Value::String("FAIL".to_string()));
            payload.insert("reason".to_string(), Value::String(reason));
            return Ok(respond(
                host,
                "ledger_verify",
                payload,
                out_receipts,
                budget,
            ));
        }
        let seq_display = python_str(&seq_value);
        let prev_hash = entry.get("prev_hash").and_then(Value::as_str).unwrap_or("");
        if prev_hash != expected_prev {
            let reason = format!("broken prev_hash linkage at index {index} (seq {seq_display})");
            let mut payload = Map::new();
            payload.insert("available".to_string(), Value::Bool(true));
            payload.insert(
                "session_id".to_string(),
                Value::String(session_id.to_string()),
            );
            payload.insert("verdict".to_string(), Value::String("FAIL".to_string()));
            payload.insert("reason".to_string(), Value::String(reason));
            return Ok(respond(
                host,
                "ledger_verify",
                payload,
                out_receipts,
                budget,
            ));
        }
        let computed_hash = compute_entry_hash(entry);
        if entry.get("entry_hash").and_then(Value::as_str) != Some(computed_hash.as_str()) {
            let reason =
                format!("hash mismatch at index {index} (seq {seq_display}): tampered data");
            let mut payload = Map::new();
            payload.insert("available".to_string(), Value::Bool(true));
            payload.insert(
                "session_id".to_string(),
                Value::String(session_id.to_string()),
            );
            payload.insert("verdict".to_string(), Value::String("FAIL".to_string()));
            payload.insert("reason".to_string(), Value::String(reason));
            return Ok(respond(
                host,
                "ledger_verify",
                payload,
                out_receipts,
                budget,
            ));
        }
        expected_prev = computed_hash;
    }

    let mut pass_payload = Map::new();
    pass_payload.insert("available".to_string(), Value::Bool(true));
    pass_payload.insert(
        "session_id".to_string(),
        Value::String(session_id.to_string()),
    );
    pass_payload.insert("verdict".to_string(), Value::String("PASS".to_string()));
    pass_payload.insert(
        "reason".to_string(),
        Value::String("chain verified successfully".to_string()),
    );
    pass_payload.insert("entries".to_string(), Value::from(chain.len() as i64));
    Ok(respond(
        host,
        "ledger_verify",
        pass_payload,
        out_receipts,
        budget,
    ))
}

/// Test/helper host type for exercising ledger functions without a full kernel.
#[derive(Clone, Debug)]
pub struct LocalLedgerHost {
    pub cwd: PathBuf,
    pub atheneum_db: PathBuf,
    pub git_head: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub timeout: i64,
}

impl LocalLedgerHost {
    pub fn new(cwd: impl Into<PathBuf>, atheneum_db: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            atheneum_db: atheneum_db.into(),
            git_head: None,
            env: None,
            timeout: 60,
        }
    }
}

impl LedgerHost for LocalLedgerHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn atheneum_db(&self) -> &Path {
        &self.atheneum_db
    }

    fn git_head(&self) -> Option<&str> {
        self.git_head.as_deref()
    }

    fn dbs(&self) -> Map<String, Value> {
        let mut dbs = Map::new();
        dbs.insert(
            "atheneum".to_string(),
            Value::String(self.atheneum_db.to_string_lossy().into_owned()),
        );
        dbs
    }

    fn run(
        &mut self,
        argv: &[String],
        receipts: &mut Vec<CommandReceipt>,
    ) -> Result<CommandReceipt> {
        let cwd = self.cwd.to_string_lossy().into_owned();
        let receipt =
            crate::receipts::run_command(argv, &cwd, self.timeout, self.env.as_ref(), None)?;
        receipts.push(receipt.clone());
        Ok(receipt)
    }
}
