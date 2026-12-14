//! Command receipts, canonical JSON and UTC timestamp formatting.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical JSON matching Python:
/// `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)`.
pub fn canonical_json(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out.into_bytes()
}

pub fn canonical_json_string(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    // JSON cannot represent non-finite numbers; serde_json cannot
                    // construct them, but keep this total just in case.
                    out.push_str("null");
                } else {
                    out.push_str(&n.to_string());
                }
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => write_canonical_string(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(v, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            // serde_json's map is currently ordered, but sort explicitly to be
            // independent of feature flags.
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_string(k, out);
                out.push(':');
                write_canonical(&map[*k], out);
            }
            out.push('}');
        }
    }
}

fn write_canonical_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if (c as u32) <= 0x7e => out.push(c),
            c if (c as u32) <= 0xffff => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => {
                let v = (c as u32) - 0x10000;
                let hi = 0xd800 + (v >> 10);
                let lo = 0xdc00 + (v & 0x3ff);
                out.push_str(&format!("\\u{:04x}\\u{:04x}", hi, lo));
            }
        }
    }
    out.push('"');
}

/// Format a UTC Unix timestamp as `YYYY-MM-DDTHH:MM:SS.ffffff+00:00`.
pub fn format_rfc3339_utc_micros(unix_secs: i64, micros: u32) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}+00:00",
        year, month, day, hour, minute, second, micros
    )
}

/// Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

pub fn now_rfc3339_micros() -> String {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => format_rfc3339_utc_micros(d.as_secs() as i64, d.subsec_micros()),
        Err(e) => {
            let d = e.duration();
            format_rfc3339_utc_micros(-(d.as_secs() as i64), d.subsec_micros())
        }
    }
}

/// A sealed `CommandReceipt` (PROTOCOL.md §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReceipt {
    pub argv: Vec<String>,
    pub cwd: String,
    pub returncode: i64,
    pub stdout: String,
    pub stderr: String,
    pub started_at: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub stdin: String,
    pub sha256: String,
    pub prev_sha256: String,
}

impl CommandReceipt {
    /// Build a receipt body without computing the seal yet.
    #[allow(clippy::too_many_arguments)]
    pub fn new_unsealed(
        argv: Vec<String>,
        cwd: String,
        returncode: i64,
        stdout: String,
        stderr: String,
        started_at: String,
        duration_ms: u64,
        timed_out: bool,
        stdin: String,
        prev_sha256: String,
    ) -> Self {
        CommandReceipt {
            argv,
            cwd,
            returncode,
            stdout,
            stderr,
            started_at,
            duration_ms,
            timed_out,
            stdin,
            sha256: String::new(),
            prev_sha256,
        }
    }

    pub fn body_value(&self, sha256: &str) -> Value {
        let mut map = Map::new();
        map.insert(
            "argv".to_string(),
            Value::Array(self.argv.iter().cloned().map(Value::String).collect()),
        );
        map.insert("cwd".to_string(), Value::String(self.cwd.clone()));
        map.insert(
            "returncode".to_string(),
            Value::Number(self.returncode.into()),
        );
        map.insert("stdout".to_string(), Value::String(self.stdout.clone()));
        map.insert("stderr".to_string(), Value::String(self.stderr.clone()));
        map.insert(
            "started_at".to_string(),
            Value::String(self.started_at.clone()),
        );
        map.insert(
            "duration_ms".to_string(),
            Value::Number(self.duration_ms.into()),
        );
        map.insert("timed_out".to_string(), Value::Bool(self.timed_out));
        map.insert("stdin".to_string(), Value::String(self.stdin.clone()));
        map.insert("sha256".to_string(), Value::String(sha256.to_string()));
        map.insert(
            "prev_sha256".to_string(),
            Value::String(self.prev_sha256.clone()),
        );
        Value::Object(map)
    }

    /// Compute the exact seal (`sha256` over canonical JSON of body with
    /// `sha256=""`), matching GKH `CommandReceipt.seal()`.
    pub fn compute_seal(&self) -> String {
        let body = self.body_value("");
        let bytes = canonical_json(&body);
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        hex::encode(hasher.finalize())
    }

    pub fn seal(&mut self) -> String {
        let h = self.compute_seal();
        self.sha256 = h.clone();
        h
    }

    pub fn to_value(&self) -> Value {
        self.body_value(&self.sha256)
    }

    /// Recompute and verify a receipt value from the wire.
    pub fn verify_value(v: &Value) -> bool {
        let obj = match v.as_object() {
            Some(o) => o,
            None => return false,
        };
        let stored = match obj.get("sha256").and_then(|x| x.as_str()) {
            Some(s) if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) => s,
            _ => return false,
        };
        let prev = match obj.get("prev_sha256").and_then(|x| x.as_str()) {
            Some(s) => s,
            None => return false,
        };
        if !(prev.is_empty() || (prev.len() == 64 && prev.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))) {
            return false;
        }
        let mut body = obj.clone();
        body.insert("sha256".to_string(), Value::String(String::new()));
        let bytes = canonical_json(&Value::Object(body));
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let computed = hex::encode(hasher.finalize());
        computed == stored
    }
}
