//! NDJSON framing and JSON-RPC 2.0 subset helpers for `gkh-code-mode-rpc/1.0`.
//!
//! Host fd 0/1 on the runner process carry exactly one compact JSON object per
//! line. Model console output is never raw stdout; it travels in `k.console`
//! notifications. The host enforces `max_frame_bytes` on every runner frame
//! (including the trailing newline) while reading, without unbounded buffering.

use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: &str = "gkh-code-mode-rpc/1.0";

/// Result of reading one bounded NDJSON frame from a buffered reader.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadLine {
    /// Complete frame bytes including the trailing newline (if present).
    Line(Vec<u8>),
    /// More than `max_bytes` were seen before a newline (frame rejected).
    TooLarge,
    /// Clean EOF at a frame boundary.
    Eof,
}

/// Read one NDJSON line while enforcing the maximum frame size including the
/// newline. Never buffers more than `max_bytes` bytes.
pub fn read_limited_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<ReadLine> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(ReadLine::Eof);
            }
            // EOF with a non-newline-terminated partial frame: return it so the
            // caller rejects it as malformed/protocol error.
            return Ok(ReadLine::Line(buf));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Ok(ReadLine::TooLarge);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(ReadLine::Line(buf));
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            reader.consume(len);
            return Ok(ReadLine::TooLarge);
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

/// Write one compact JSON value followed by `\n` and flush.
pub fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> std::io::Result<()> {
    let line = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Parse a runner protocol frame. Returns `Err(detail)` for non-JSON or
/// non-object frames; UTF-8 is validated by `serde_json`.
pub fn parse_frame(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("empty frame".to_string());
    }
    if bytes.ends_with(b"\n") {
        // Strip exactly the line terminator; JSON trailing whitespace is fine
        // either way, but this keeps error details clean.
        let stripped = &bytes[..bytes.len() - 1];
        if stripped.is_empty() {
            return Err("empty frame".to_string());
        }
        match serde_json::from_slice::<Value>(stripped) {
            Ok(Value::Object(map)) => Ok(Value::Object(map)),
            Ok(_) => Err("protocol frame is not a JSON object".to_string()),
            Err(err) => Err(format!("invalid JSON frame: {err}")),
        }
    } else {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(map)) => Ok(Value::Object(map)),
            Ok(_) => Err("protocol frame is not a JSON object".to_string()),
            Err(err) => Err(format!("invalid JSON frame: {err}")),
        }
    }
}

/// Build a JSON-RPC 2.0 request.
pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Build a JSON-RPC 2.0 success response.
pub fn response(id: u64, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Build a JSON-RPC 2.0 error response with `data.class`.
pub fn error_response(id: u64, code: i64, class: &str, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
            "data": {"class": class},
        },
    })
}

/// Optional notification helper (e.g. reserved `cancel`).
#[allow(dead_code)]
pub fn notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Host error codes per contract §3.4.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const UNKNOWN_METHOD: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const PERMISSION_DENIED: i64 = -32001;
    pub const UNKNOWN_VERB: i64 = -32002;
    pub const INVALID_ARGUMENTS: i64 = -32003;
    pub const BUDGET_EXCEEDED: i64 = -32004;
    pub const MAX_CALLS_EXCEEDED: i64 = -32005;
    pub const PROTOCOL_ERROR: i64 = -32006;
    pub const HOST_ERROR: i64 = -32007;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn bounded_reader_accepts_exact_limit_and_rejects_oversize() {
        let mut r = BufReader::new(&b"abc\n12345\n"[..]);
        // "abc\n" is 4 bytes including newline.
        assert_eq!(
            read_limited_line(&mut r, 4).unwrap(),
            ReadLine::Line(b"abc\n".to_vec())
        );
        // "12345\n" is 6 bytes > 4.
        assert_eq!(read_limited_line(&mut r, 4).unwrap(), ReadLine::TooLarge);
    }

    #[test]
    fn bounded_reader_eof_partial() {
        let mut r = BufReader::new(&b"abc"[..]);
        assert_eq!(
            read_limited_line(&mut r, 10).unwrap(),
            ReadLine::Line(b"abc".to_vec())
        );
        let mut r2 = BufReader::new(&b""[..]);
        assert_eq!(read_limited_line(&mut r2, 10).unwrap(), ReadLine::Eof);
    }

    #[test]
    fn parse_frame_rejects_non_object_and_malformed() {
        assert!(parse_frame(b"not json\n").is_err());
        assert!(parse_frame(b"[1,2]\n").is_err());
        assert!(parse_frame(b"{\"a\":1}\n").is_ok());
        assert!(parse_frame(b"\n").is_err());
    }

    #[test]
    fn write_is_compact_single_line() {
        let mut out = Vec::new();
        let v = json!({"a": 1, "b": "x\ny"});
        write_json_line(&mut out, &v).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches('\n').count(), 1);
        assert!(text.ends_with('\n'));
        assert!(text.contains("\\n"));
    }
}
