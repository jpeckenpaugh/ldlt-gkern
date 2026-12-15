//! Canonical result serialization and workspace snapshot helpers.
//!
//! Results are emitted as pretty JSON with two-space indentation, insertion key
//! order (serde_json `preserve_order`) and a trailing newline. The snapshot
//! follows `result.schema.json`: regular files under the workspace, excluding
//! `.git/`, sorted by relative path, symlinks not followed.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

/// Serialize a result/extract value for CLI output.
pub fn to_pretty_text(value: &Value) -> Result<String, String> {
    let mut text =
        serde_json::to_string_pretty(value).map_err(|e| format!("serialize JSON result: {e}"))?;
    text.push('\n');
    Ok(text)
}

/// Longest UTF-8 scalar-boundary prefix of `text` whose byte length is at most
/// `max_bytes`.
pub fn utf8_prefix_within(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

/// Truncate a string to at most `max_bytes` UTF-8 bytes without splitting a
/// scalar value.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    utf8_prefix_within(text, max_bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Build `snapshot.workspace_files` for the workspace rooted at `workspace`.
pub fn snapshot_workspace(workspace: &Path) -> Result<Value, String> {
    let mut files: Vec<(String, Value)> = Vec::new();
    walk(workspace, "", &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut map = Map::new();
    for (rel, value) in files {
        map.insert(rel, value);
    }
    Ok(Value::Object(map))
}

fn walk(dir: &Path, rel_prefix: &str, out: &mut Vec<(String, Value)>) -> Result<(), String> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
        .map_err(|e| format!("read_dir {}: {e}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| format!("file_type {}: {e}", path.display()))?;
        if file_type.is_symlink() {
            // Symlinks are not followed and are not regular files.
            continue;
        }
        if file_type.is_dir() {
            if rel == ".git" || rel.starts_with(".git/") {
                continue;
            }
            walk(&path, &rel, out)?;
        } else if file_type.is_file() {
            let bytes = fs::read(&path)
                .map_err(|e| format!("read snapshot file {}: {e}", path.display()))?;
            let size = bytes.len() as u64;
            let sha = sha256_hex(&bytes);
            let mut map = Map::new();
            map.insert("sha256".to_string(), Value::String(sha));
            map.insert("size".to_string(), Value::from(size));
            match String::from_utf8(bytes) {
                Ok(text) => {
                    map.insert("encoding".to_string(), Value::String("utf8".to_string()));
                    map.insert("text".to_string(), Value::String(text));
                }
                Err(_) => {
                    map.insert("encoding".to_string(), Value::String("base64".to_string()));
                    map.insert("text".to_string(), Value::Null);
                }
            }
            out.push((rel, Value::Object(map)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_prefix_respects_scalar_boundaries() {
        assert_eq!(utf8_prefix_within("ééé", 5), "éé");
        assert_eq!(utf8_prefix_within("ééé", 4), "éé");
        assert_eq!(utf8_prefix_within("abc", 5), "abc");
        assert_eq!(utf8_prefix_within("abc", 0), "");
    }

    #[test]
    fn pretty_text_has_trailing_newline() {
        let v = serde_json::json!({"a": 1});
        let s = to_pretty_text(&v).unwrap();
        assert_eq!(s, "{\n  \"a\": 1\n}\n");
    }
}
