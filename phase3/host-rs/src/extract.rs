//! Deterministic, pure extraction and compile-only validation.
//!
//! Extraction never executes model text. Syntax checks use the real language
//! runtimes: JavaScript compiles the contract async wrapper with `vm.Script`
//! (no `runInContext`); Python uses `compile`/`ast.parse`. Candidates are
//! checked in one short-lived helper process per extraction call.

use crate::runtime::run_captured;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    JavaScript,
    Python,
}

impl Language {
    pub fn parse_cli(value: &str) -> Option<Self> {
        match value {
            "javascript" | "js" => Some(Self::JavaScript),
            "python" | "py" => Some(Self::Python),
            _ => None,
        }
    }

    pub fn parse_exact(value: &str) -> Option<Self> {
        match value {
            "javascript" => Some(Self::JavaScript),
            "python" => Some(Self::Python),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::JavaScript => "javascript",
            Self::Python => "python",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractError {
    pub class: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractMethod {
    FenceLanguage,
    FenceGeneric,
    Bare,
    None,
}

impl ExtractMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FenceLanguage => "fence_language",
            Self::FenceGeneric => "fence_generic",
            Self::Bare => "bare",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractOutcome {
    pub method: ExtractMethod,
    pub code: Option<String>,
    pub error: Option<ExtractError>,
}

impl ExtractOutcome {
    fn none() -> Self {
        Self {
            method: ExtractMethod::None,
            code: None,
            error: None,
        }
    }

    fn found(method: ExtractMethod, code: String) -> Self {
        Self {
            method,
            code: Some(code),
            error: None,
        }
    }

    fn internal_error(class: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            method: ExtractMethod::None,
            code: None,
            error: Some(ExtractError {
                class: class.into(),
                message: message.into(),
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub source: String,
    /// Python bare fallback: reject syntax errors and trivial top-level
    /// Name/Constant expressions. JavaScript bare fallback uses token
    /// rejection in the host and only needs compile validation.
    pub bare: bool,
}

/// Resolved runtime executables used only for compile-only validation.
pub struct CompileTools {
    pub node_executable: Option<String>,
    pub python_executable: Option<String>,
    pub runtimes_dir: PathBuf,
}

impl CompileTools {
    fn check_candidates(
        &self,
        language: Language,
        candidates: &[Candidate],
    ) -> Result<Vec<bool>, String> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let items: Vec<Value> = candidates
            .iter()
            .map(|candidate| {
                serde_json::json!({
                    "source": candidate.source,
                    "mode": if candidate.bare { "bare" } else { "compile" },
                })
            })
            .collect();
        let payload = serde_json::to_vec(&Value::Array(items))
            .map_err(|e| format!("serialize compile candidates: {e}"))?;
        let env = crate::runtime::clean_tool_env();
        let output = match language {
            Language::JavaScript => {
                let node = self
                    .node_executable
                    .as_ref()
                    .ok_or_else(|| "node runtime not resolved for extraction".to_string())?;
                let args = vec![
                    "--permission".to_string(),
                    format!("--allow-fs-read={}", self.runtimes_dir.to_string_lossy()),
                    "-e".to_string(),
                    JS_CHECK_SCRIPT.to_string(),
                ];
                run_captured(node, &args, &env, None, Some(&payload))?
            }
            Language::Python => {
                let python = self
                    .python_executable
                    .as_ref()
                    .ok_or_else(|| "python runtime not resolved for extraction".to_string())?;
                let args = vec![
                    "-I".to_string(),
                    "-B".to_string(),
                    "-c".to_string(),
                    PY_CHECK_SCRIPT.to_string(),
                ];
                run_captured(python, &args, &env, None, Some(&payload))?
            }
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(format!(
                "extraction compile helper failed ({}): {}{}",
                output.status,
                stderr.trim(),
                stdout.trim()
            ));
        }
        let parsed: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("compile helper returned invalid JSON: {e}"))?;
        let array = parsed
            .as_array()
            .ok_or_else(|| "compile helper returned non-array JSON".to_string())?;
        if array.len() != candidates.len() {
            return Err(format!(
                "compile helper returned {} results for {} candidates",
                array.len(),
                candidates.len()
            ));
        }
        let mut results = Vec::with_capacity(array.len());
        for item in array {
            let ok = item
                .get("ok")
                .and_then(Value::as_bool)
                .ok_or_else(|| "compile helper result missing boolean 'ok'".to_string())?;
            results.push(ok);
        }
        Ok(results)
    }
}

/// Extract code from a model `response_text` using the contract §5 algorithm.
pub fn extract(language: Language, text: &str, tools: &CompileTools) -> ExtractOutcome {
    if let Some(pos) = text.rfind("[HARNESS RULE") {
        let suffix = &text[pos..];
        let outcome = extract_raw(language, suffix, tools);
        if outcome.code.is_some() {
            return outcome;
        }
    }
    extract_raw(language, text, tools)
}

#[derive(Clone, Debug)]
struct Fence {
    info: String,
    body: String,
}

fn extract_raw(language: Language, text: &str, tools: &CompileTools) -> ExtractOutcome {
    let fences = collect_fences(text);
    let mut entries: Vec<(ExtractMethod, Candidate)> = Vec::new();

    for fence in &fences {
        if language_tag_matches(language, &fence.info) {
            entries.push((
                ExtractMethod::FenceLanguage,
                Candidate {
                    source: fence.body.trim().to_string(),
                    bare: false,
                },
            ));
        }
    }
    for fence in &fences {
        if fence.info.trim().is_empty() {
            entries.push((
                ExtractMethod::FenceGeneric,
                Candidate {
                    source: fence.body.trim().to_string(),
                    bare: false,
                },
            ));
        }
    }

    let stripped = text.trim();
    let bare_allowed =
        !stripped.is_empty() && !starts_with_terminal_token(stripped) && !stripped.contains("```");
    if bare_allowed {
        let reject = match language {
            Language::JavaScript => {
                is_js_identifier_member_chain(stripped) || is_js_literal(stripped)
            }
            Language::Python => false,
        };
        if !reject {
            entries.push((
                ExtractMethod::Bare,
                Candidate {
                    source: stripped.to_string(),
                    bare: language == Language::Python,
                },
            ));
        }
    }

    if entries.is_empty() {
        return ExtractOutcome::none();
    }
    let candidates: Vec<Candidate> = entries.iter().map(|(_, c)| c.clone()).collect();
    let results = match tools.check_candidates(language, &candidates) {
        Ok(results) => results,
        Err(err) => return ExtractOutcome::internal_error("ExtractionError", err),
    };
    for ((method, candidate), ok) in entries.into_iter().zip(results) {
        if ok {
            return ExtractOutcome::found(method, candidate.source);
        }
    }
    ExtractOutcome::none()
}

fn language_tag_matches(language: Language, info: &str) -> bool {
    let tag = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match language {
        Language::JavaScript => tag == "javascript" || tag == "js",
        Language::Python => tag == "python",
    }
}

fn normalize_line_for_fence(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// Parse an opening fence line: optional leading spaces/tabs, then ```` ``` ````
/// and an info string. Returns the info string (possibly empty).
fn parse_open_fence(line: &str) -> Option<String> {
    let line = normalize_line_for_fence(line);
    let trimmed = line.trim_start_matches([' ', '\t']);
    let rest = trimmed.strip_prefix("```")?;
    Some(rest.to_string())
}

/// Closing fence line: optional spaces, only backticks (at least three), then
/// optional spaces.
fn is_close_fence(line: &str) -> bool {
    let line = normalize_line_for_fence(line);
    let trimmed = line.trim_start_matches([' ', '\t']);
    let end = trimmed.trim_end_matches([' ', '\t']);
    end.len() >= 3 && end.chars().all(|c| c == '`')
}

fn collect_fences(text: &str) -> Vec<Fence> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut fences = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let Some(info) = parse_open_fence(lines[i]) else {
            i += 1;
            continue;
        };
        let start = i + 1;
        let mut j = start;
        while j < lines.len() && !is_close_fence(lines[j]) {
            j += 1;
        }
        let body = lines[start..j].join("\n");
        fences.push(Fence { info, body });
        if j < lines.len() {
            i = j + 1;
        } else {
            break;
        }
    }
    fences
}

fn starts_with_terminal_token(text: &str) -> bool {
    for token in ["DONE", "UNKNOWN"] {
        if let Some(rest) = text.strip_prefix(token) {
            let boundary = rest
                .chars()
                .next()
                .map(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(true);
            if boundary {
                return true;
            }
        }
    }
    false
}

fn is_js_identifier_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$'
}

fn is_js_identifier_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn is_js_identifier(part: &str) -> bool {
    let mut chars = part.chars();
    match chars.next() {
        Some(first) if is_js_identifier_start(first) => chars.all(is_js_identifier_continue),
        _ => false,
    }
}

/// Contract regex: `^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*$`.
fn is_js_identifier_member_chain(text: &str) -> bool {
    let mut parts = text.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_js_identifier(first) {
        return false;
    }
    parts.all(is_js_identifier)
}

fn quoted_literal_spans_whole(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let quote = bytes[0];
    if quote != b'"' && quote != b'\'' && quote != b'`' {
        return false;
    }
    let mut i = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if quote == b'`' && b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // Template substitution is not a plain string literal.
            return false;
        }
        if b == quote {
            return i + 1 == bytes.len();
        }
        if b == b'\n' || b == b'\r' {
            return false;
        }
        i += 1;
    }
    false
}

fn digits_and_underscores(text: &str, radix: u32) -> bool {
    let mut saw_digit = false;
    for c in text.chars() {
        if c == '_' {
            continue;
        }
        if c.is_digit(radix) {
            saw_digit = true;
        } else {
            return false;
        }
    }
    saw_digit
}

fn is_js_number_literal(text: &str) -> bool {
    let unsigned = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if unsigned.is_empty() {
        return false;
    }
    let lower = unsigned.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("0x") {
        let digits = rest.strip_suffix('n').unwrap_or(rest);
        return !digits.is_empty() && digits_and_underscores(digits, 16);
    }
    if let Some(rest) = lower.strip_prefix("0b") {
        let digits = rest.strip_suffix('n').unwrap_or(rest);
        return !digits.is_empty() && digits_and_underscores(digits, 2);
    }
    if let Some(rest) = lower.strip_prefix("0o") {
        let digits = rest.strip_suffix('n').unwrap_or(rest);
        return !digits.is_empty() && digits_and_underscores(digits, 8);
    }
    // Decimal (optionally BigInt suffix without fraction/exponent).
    let mut chars = unsigned.chars().peekable();
    let mut saw_digit = false;
    let mut used_fraction_or_exponent = false;
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            saw_digit = true;
            chars.next();
        } else if c == '_' {
            chars.next();
        } else {
            break;
        }
    }
    if chars.peek() == Some(&'.') {
        used_fraction_or_exponent = true;
        chars.next();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                saw_digit = true;
                chars.next();
            } else if c == '_' {
                chars.next();
            } else {
                break;
            }
        }
    }
    if !saw_digit {
        return false;
    }
    if matches!(chars.peek(), Some('e') | Some('E')) {
        used_fraction_or_exponent = true;
        chars.next();
        if matches!(chars.peek(), Some('+') | Some('-')) {
            chars.next();
        }
        let mut exp_digit = false;
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                exp_digit = true;
                chars.next();
            } else if c == '_' {
                chars.next();
            } else {
                break;
            }
        }
        if !exp_digit {
            return false;
        }
    }
    if chars.peek() == Some(&'n') {
        if used_fraction_or_exponent {
            return false;
        }
        chars.next();
    }
    chars.next().is_none()
}

fn is_js_literal(text: &str) -> bool {
    if matches!(text, "true" | "false" | "null" | "undefined") {
        return true;
    }
    quoted_literal_spans_whole(text) || is_js_number_literal(text)
}

const JS_CHECK_SCRIPT: &str = r#"const vm = require('node:vm');
const fs = require('node:fs');
let data = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => { data += chunk; });
process.stdin.on('end', () => {
  let items;
  try { items = JSON.parse(data); } catch (e) { process.exit(3); }
  const out = [];
  for (const item of items) {
    const wrapped = '(async () => {\n"use strict";\n' + item.source + '\n})()';
    let ok = false;
    try { new vm.Script(wrapped, {filename: '<model>'}); ok = true; } catch (e) { ok = false; }
    out.push({ok: ok});
  }
  fs.writeSync(1, JSON.stringify(out));
});
"#;

const PY_CHECK_SCRIPT: &str = r#"import sys, json, ast
data = sys.stdin.buffer.read().decode('utf-8')
items = json.loads(data)
out = []
for item in items:
    src = item['source']
    mode = item.get('mode', 'compile')
    if mode == 'bare':
        try:
            tree = ast.parse(src, filename='<model>', mode='exec')
            body = tree.body
            nontrivial = any(
                not (isinstance(stmt, ast.Expr) and isinstance(stmt.value, (ast.Name, ast.Constant)))
                for stmt in body
            )
            out.append({'ok': bool(body) and nontrivial})
        except BaseException:
            out.append({'ok': False})
    else:
        try:
            compile(src, '<model>', 'exec')
            out.append({'ok': True})
        except BaseException:
            out.append({'ok': False})
sys.stdout.write(json.dumps(out, separators=(',', ':')))
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_token_boundary() {
        assert!(starts_with_terminal_token("DONE"));
        assert!(starts_with_terminal_token("DONE."));
        assert!(starts_with_terminal_token("UNKNOWN now"));
        assert!(!starts_with_terminal_token("DONEnow"));
        assert!(!starts_with_terminal_token("UNKNOWN_x"));
    }

    #[test]
    fn js_identifier_member_chain_matches_contract_regex() {
        assert!(is_js_identifier_member_chain("hello"));
        assert!(is_js_identifier_member_chain("a.b.c"));
        assert!(is_js_identifier_member_chain("$k._x2"));
        assert!(!is_js_identifier_member_chain("a."));
        assert!(!is_js_identifier_member_chain("1a"));
        assert!(!is_js_identifier_member_chain("a + b"));
    }

    #[test]
    fn js_literal_detection() {
        assert!(is_js_literal("\"literal\""));
        assert!(is_js_literal("'a\\'b'"));
        assert!(is_js_literal("42"));
        assert!(is_js_literal("-1.5e-3"));
        assert!(is_js_literal("0x1f"));
        assert!(is_js_literal("10n"));
        assert!(is_js_literal("true"));
        assert!(is_js_literal("null"));
        assert!(!is_js_literal("\"a\" + \"b\""));
        assert!(!is_js_literal("foo(1)"));
        assert!(!is_js_literal("1 + 2"));
    }

    #[test]
    fn fence_line_detection() {
        assert_eq!(parse_open_fence("  ```js"), Some("js".to_string()));
        assert_eq!(parse_open_fence("```"), Some("".to_string()));
        assert!(is_close_fence("  ```  "));
        assert!(is_close_fence("````"));
        assert!(!is_close_fence("```js"));
        assert!(!is_close_fence("``` js"));
    }

    #[test]
    fn collects_blocks_in_document_order() {
        let text = "x\n```js\na\n```\ntext\n```\nb\n```";
        let fences = collect_fences(text);
        assert_eq!(fences.len(), 2);
        assert_eq!(fences[0].info, "js");
        assert_eq!(fences[0].body, "a");
        assert_eq!(fences[1].info, "");
        assert_eq!(fences[1].body, "b");
    }
}
