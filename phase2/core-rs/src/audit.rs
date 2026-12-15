//! Deliverables auditor deterministic floor.
//!
//! Direct port of `grounded_kernel/audit.py`: banned-pattern scan, git changed
//! file discovery, test re-execution, claim re-execution, verdict precedence,
//! and exact payload key order / failure strings from `PARITY_CONTRACT.md`.

use crate::error::{KernelError, Result};
use crate::json::python_repr;
use crate::kernel::{py_splitlines, resolve_path_strict_false, tail_text, Kernel};
use crate::receipts::CommandReceipt;
use crate::responses::{make_response, Response};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const AUDITOR_PATTERN_MODULES: [&str; 3] = ["audit.py", "detectors.py", "audit_security.py"];
const MARKER_PATTERNS: [&str; 10] = [
    "todo!",
    "unimplemented!",
    "fixme",
    "FIXME",
    "TODO",
    "HACK",
    "XXX",
    "for now",
    "placeholder",
    "temporary",
];

/// Python `repr(value)` for JSON values (used in validation failure text).
pub fn py_repr_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => python_repr(s),
        Value::Array(items) => {
            let inner = items
                .iter()
                .map(py_repr_value)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{inner}]")
        }
        Value::Object(map) => {
            let inner = map
                .iter()
                .map(|(key, val)| format!("{}: {}", python_repr(key), py_repr_value(val)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
    }
}

fn py_path_cmp(a: &Path, b: &Path) -> Ordering {
    let a_parts: Vec<_> = a.components().collect();
    let b_parts: Vec<_> = b.components().collect();
    for (left, right) in a_parts.iter().zip(b_parts.iter()) {
        let ord = left
            .as_os_str()
            .as_encoded_bytes()
            .cmp(right.as_os_str().as_encoded_bytes());
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a_parts.len().cmp(&b_parts.len())
}

fn sort_py_paths(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| py_path_cmp(a, b));
}

fn relative_posix(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[derive(Clone, Debug)]
struct Hit {
    file: String,
    line: Option<i64>,
    pattern: String,
    text: String,
}

impl Hit {
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("file".to_string(), Value::String(self.file.clone()));
        map.insert(
            "line".to_string(),
            self.line.map(Value::from).unwrap_or(Value::Null),
        );
        map.insert("pattern".to_string(), Value::String(self.pattern.clone()));
        map.insert("text".to_string(), Value::String(self.text.clone()));
        Value::Object(map)
    }
}

fn matches_auditor_string_prefix(stripped: &str) -> bool {
    let mut chars = stripped.chars();
    let mut prefix_count = 0usize;
    let mut rest = stripped;
    while prefix_count < 2 {
        match chars.next() {
            Some(c) if "rRfFbBuU".contains(c) => {
                prefix_count += 1;
                rest = &rest[c.len_utf8()..];
            }
            _ => break,
        }
    }
    rest.starts_with("'''")
        || rest.starts_with("\"\"\"")
        || rest.starts_with('\'')
        || rest.starts_with('"')
}

fn has_reason_assignment(line: &str) -> bool {
    let bytes = line.as_bytes();
    let needle = b"reason";
    let mut idx = 0usize;
    while idx + needle.len() <= bytes.len() {
        if &bytes[idx..idx + needle.len()] == needle {
            let after = &line[idx + needle.len()..];
            let trimmed = after.trim_start_matches(char::is_whitespace);
            if trimmed.starts_with('=') {
                return true;
            }
        }
        idx += 1;
    }
    false
}

fn has_stub_return(line: &str) -> bool {
    let mut search_from = 0usize;
    while let Some(pos) = line[search_from..].find("return") {
        let start = search_from + pos;
        let mut rest = &line[start + "return".len()..];
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        if trimmed.len() == rest.len() {
            search_from = start + "return".len();
            continue;
        }
        rest = trimmed;
        let mut matched = false;
        for alt in ["true", "false", "Ok(())", "Ok(0)", "Ok(\"\")"] {
            if let Some(after) = rest.strip_prefix(alt) {
                let after_ws = after.trim_start_matches(char::is_whitespace);
                if after_ws.starts_with(';') {
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            return true;
        }
        search_from = start + "return".len();
    }
    false
}

fn scan_file(path: &Path, root: &Path, language: &str) -> Vec<Hit> {
    let rel = relative_posix(path, root);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return vec![Hit {
                file: rel,
                line: None,
                pattern: "<unreadable file>".to_string(),
                text: err.to_string(),
            }]
        }
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let is_auditor_module = path
        .file_name()
        .map(|name| AUDITOR_PATTERN_MODULES.contains(&name.to_string_lossy().as_ref()))
        .unwrap_or(false);
    let mut hits = Vec::new();
    for (idx, line) in py_splitlines(&text, false).iter().enumerate() {
        let lineno = (idx + 1) as i64;
        let stripped = line.trim();
        let snippet: String = stripped.chars().take(160).collect();
        let exempt_line = is_auditor_module && matches_auditor_string_prefix(stripped);
        if !exempt_line {
            for marker in MARKER_PATTERNS {
                if line.contains(marker) {
                    hits.push(Hit {
                        file: rel.clone(),
                        line: Some(lineno),
                        pattern: marker.to_string(),
                        text: snippet.clone(),
                    });
                }
            }
        }
        if language == "rust" {
            if line.contains("#[allow(") && !has_reason_assignment(line) {
                hits.push(Hit {
                    file: rel.clone(),
                    line: Some(lineno),
                    pattern: "#[allow( without reason =".to_string(),
                    text: snippet.clone(),
                });
            }
            if has_stub_return(line) && !line.contains("#[cfg(test)") {
                hits.push(Hit {
                    file: rel.clone(),
                    line: Some(lineno),
                    pattern: "hardcoded stub return".to_string(),
                    text: snippet.clone(),
                });
            }
        }
    }
    hits
}

fn collect_rust_files(root: &Path) -> Vec<PathBuf> {
    let src_dir = root.join("src");
    let mut files = Vec::new();
    if !src_dir.is_dir() {
        return files;
    }
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                    continue;
                }
                walk(&path, files);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                files.push(path);
            }
        }
    }
    walk(&src_dir, &mut files);
    sort_py_paths(&mut files);
    files
}

fn collect_python_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    fn walk(dir: &Path, root: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                walk(&path, root, files);
            } else if path.extension().and_then(|e| e.to_str()) == Some("py") {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let excluded = rel.components().any(|part| {
                    let s = part.as_os_str().to_string_lossy();
                    s.starts_with('.') || s == "target"
                });
                if !excluded {
                    files.push(path);
                }
            }
        }
    }
    walk(root, root, &mut files);
    sort_py_paths(&mut files);
    files
}

fn source_files(root: &Path) -> (&'static str, Vec<PathBuf>) {
    let rust = collect_rust_files(root);
    if !rust.is_empty() {
        return ("rust", rust);
    }
    let py = collect_python_files(root);
    if !py.is_empty() {
        return ("python", py);
    }
    ("none", Vec::new())
}

fn git_changed_files(
    kernel: &mut Kernel,
    root: &Path,
    receipts: &mut Vec<CommandReceipt>,
) -> Result<Option<Vec<PathBuf>>> {
    let root_str = root.to_string_lossy().into_owned();
    let check_argv = vec![
        "git".to_string(),
        "rev-parse".to_string(),
        "--is-inside-work-tree".to_string(),
    ];
    let r_check = match kernel.run_argv(&check_argv, receipts, Some(&root_str), Some(30), None) {
        Ok(receipt) => receipt,
        Err(_) => return Ok(None),
    };
    if r_check.returncode != 0 || r_check.stdout.trim() != "true" {
        return Ok(None);
    }

    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
    let diff_argv = vec![
        "git".to_string(),
        "diff".to_string(),
        "--name-only".to_string(),
        "HEAD".to_string(),
    ];
    let r_diff = kernel.run_argv(&diff_argv, receipts, Some(&root_str), Some(30), None)?;
    if r_diff.returncode == 0 {
        for line in py_splitlines(&r_diff.stdout, false) {
            let line = line.trim();
            if !line.is_empty() {
                paths.insert(resolve_path_strict_false(&root.join(line)));
            }
        }
    } else {
        let cached_argv = vec![
            "git".to_string(),
            "diff".to_string(),
            "--name-only".to_string(),
            "--cached".to_string(),
        ];
        let r_cached = kernel.run_argv(&cached_argv, receipts, Some(&root_str), Some(30), None)?;
        if r_cached.returncode == 0 {
            for line in py_splitlines(&r_cached.stdout, false) {
                let line = line.trim();
                if !line.is_empty() {
                    paths.insert(resolve_path_strict_false(&root.join(line)));
                }
            }
        }
    }
    let untracked_argv = vec![
        "git".to_string(),
        "ls-files".to_string(),
        "--others".to_string(),
        "--exclude-standard".to_string(),
    ];
    let r_untracked =
        kernel.run_argv(&untracked_argv, receipts, Some(&root_str), Some(30), None)?;
    if r_untracked.returncode == 0 {
        for line in py_splitlines(&r_untracked.stdout, false) {
            let line = line.trim();
            if !line.is_empty() {
                paths.insert(resolve_path_strict_false(&root.join(line)));
            }
        }
    }
    let mut changed: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
    sort_py_paths(&mut changed);
    Ok(Some(changed))
}

struct Claim {
    command: String,
    expected_substring: String,
}

fn validate_claims(claims: &Value) -> Result<Vec<Claim>> {
    let items = claims
        .as_array()
        .ok_or_else(|| KernelError::Kernel("claims must be a list".to_string()))?;
    let mut parsed = Vec::new();
    for (i, claim) in items.iter().enumerate() {
        let valid = claim.as_object().is_some_and(|obj| {
            obj.get("command").is_some_and(Value::is_string)
                && obj.get("expected_substring").is_some_and(Value::is_string)
        });
        if !valid {
            return Err(KernelError::Kernel(format!(
                "claims[{i}] must be a dict with string keys 'command' and 'expected_substring'; got {}",
                py_repr_value(claim)
            )));
        }
        let obj = claim.as_object().expect("validated object");
        parsed.push(Claim {
            command: obj["command"].as_str().unwrap_or("").to_string(),
            expected_substring: obj["expected_substring"].as_str().unwrap_or("").to_string(),
        });
    }
    Ok(parsed)
}

fn expand_user_path(path: &str, kernel: &Kernel) -> PathBuf {
    if path == "~" || path.starts_with("~/") {
        let home = kernel
            .env
            .get("HOME")
            .cloned()
            .or_else(|| std::env::var("HOME").ok())
            .unwrap_or_default();
        if path == "~" {
            return PathBuf::from(home);
        }
        return PathBuf::from(home).join(&path[2..]);
    }
    PathBuf::from(path)
}

fn response_tail(text: &str) -> (String, bool) {
    tail_text(text, 2000)
}

/// `Kernel.audit_deliverables` implementation.
pub fn audit_deliverables(
    kernel: &mut Kernel,
    path: &str,
    claims: Option<&Value>,
    budget: i64,
    scan_scope: &str,
) -> Result<Response> {
    if scan_scope != "diff" && scan_scope != "repo" {
        return Err(KernelError::Kernel(format!(
            "invalid scan_scope: {}; must be 'diff' or 'repo'",
            python_repr(scan_scope)
        )));
    }
    let expanded = expand_user_path(path, kernel);
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        Path::new(&kernel.cwd).join(expanded)
    };
    let root = resolve_path_strict_false(&abs);
    if !root.is_dir() {
        return Err(KernelError::Kernel(format!(
            "audit target is not a directory: {}",
            root.to_string_lossy()
        )));
    }
    let parsed_claims = match claims {
        Some(value) => Some(validate_claims(value)?),
        None => None,
    };

    let mut receipts: Vec<CommandReceipt> = Vec::new();
    let (language, all_files) = source_files(&root);
    let mut scan_hits: Vec<Hit> = Vec::new();
    let mut scan_check = Map::new();
    let scan_status: String;
    if language == "none" {
        scan_status = "INCONCLUSIVE".to_string();
        scan_check.insert("status".to_string(), Value::String(scan_status.clone()));
        scan_check.insert("language".to_string(), Value::String("none".to_string()));
        scan_check.insert("files_scanned".to_string(), Value::from(0));
        scan_check.insert(
            "note".to_string(),
            Value::String(
                "no Rust (src/**/*.rs) or Python (**/*.py) source files found; the banned-pattern scan covered nothing."
                    .to_string(),
            ),
        );
    } else if scan_scope == "diff" {
        let changed = git_changed_files(kernel, &root, &mut receipts)?;
        let files: Vec<PathBuf> = match changed {
            None => all_files.clone(),
            Some(changed_files) => {
                let mut filtered: Vec<PathBuf> = Vec::new();
                if language == "rust" {
                    let src_root = root.join("src");
                    if src_root.is_dir() {
                        for p in changed_files {
                            if p.extension().and_then(|e| e.to_str()) == Some("rs")
                                && p.starts_with(&src_root)
                            {
                                filtered.push(p);
                            }
                        }
                    }
                } else if language == "python" {
                    for p in changed_files {
                        if p.extension().and_then(|e| e.to_str()) == Some("py")
                            && p.starts_with(&root)
                        {
                            let rel = p.strip_prefix(&root).unwrap_or(&p);
                            let excluded = rel.components().any(|part| {
                                let s = part.as_os_str().to_string_lossy();
                                s.starts_with('.') || s == "target"
                            });
                            if !excluded {
                                filtered.push(p);
                            }
                        }
                    }
                }
                filtered
            }
        };
        if files.is_empty() {
            scan_status = "PASS".to_string();
            scan_check.insert("status".to_string(), Value::String(scan_status.clone()));
            scan_check.insert("language".to_string(), Value::String(language.to_string()));
            scan_check.insert("files_scanned".to_string(), Value::from(0));
            scan_check.insert(
                "note".to_string(),
                Value::String("no changed files \u{2014} nothing to scan".to_string()),
            );
            scan_check.insert(
                "policy_source".to_string(),
                Value::String("AGENTS.md pre-commit scan (verbatim pattern set)".to_string()),
            );
        } else {
            for file in &files {
                scan_hits.extend(scan_file(file, &root, language));
            }
            scan_status = if scan_hits.is_empty() {
                "PASS".to_string()
            } else {
                "FAIL".to_string()
            };
            scan_check.insert("status".to_string(), Value::String(scan_status.clone()));
            scan_check.insert("language".to_string(), Value::String(language.to_string()));
            scan_check.insert("files_scanned".to_string(), Value::from(files.len() as i64));
            scan_check.insert(
                "hits".to_string(),
                Value::Array(scan_hits.iter().map(Hit::to_value).collect()),
            );
            scan_check.insert(
                "policy_source".to_string(),
                Value::String("AGENTS.md pre-commit scan (verbatim pattern set)".to_string()),
            );
        }
    } else {
        let files = all_files;
        for file in &files {
            scan_hits.extend(scan_file(file, &root, language));
        }
        scan_status = if scan_hits.is_empty() {
            "PASS".to_string()
        } else {
            "FAIL".to_string()
        };
        scan_check.insert("status".to_string(), Value::String(scan_status.clone()));
        scan_check.insert("language".to_string(), Value::String(language.to_string()));
        scan_check.insert("files_scanned".to_string(), Value::from(files.len() as i64));
        scan_check.insert(
            "hits".to_string(),
            Value::Array(scan_hits.iter().map(Hit::to_value).collect()),
        );
        scan_check.insert(
            "policy_source".to_string(),
            Value::String("AGENTS.md pre-commit scan (verbatim pattern set)".to_string()),
        );
    }

    let nested_audit = kernel
        .env
        .get("GKH_IN_AUDIT")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let mut test_check = Map::new();
    let test_status: String;
    if nested_audit {
        test_status = "INCONCLUSIVE".to_string();
        test_check.insert("status".to_string(), Value::String(test_status.clone()));
        test_check.insert(
            "note".to_string(),
            Value::String("nested audit invocation skipped to prevent recursion".to_string()),
        );
        test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
    } else {
        let mut child_env = kernel.env.clone();
        child_env.retain(|key, _| !key.starts_with("GKH_LLM_"));
        child_env.insert("GKH_IN_AUDIT".to_string(), "1".to_string());
        let root_str = root.to_string_lossy().into_owned();
        if root.join("Cargo.toml").exists() {
            let argv = vec!["cargo".to_string(), "test".to_string(), "--lib".to_string()];
            match kernel.run_argv(
                &argv,
                &mut receipts,
                Some(&root_str),
                Some(kernel.gate_timeout),
                Some(&child_env),
            ) {
                Err(exc) => {
                    test_status = "INCONCLUSIVE".to_string();
                    test_check.insert("status".to_string(), Value::String(test_status.clone()));
                    test_check.insert(
                        "note".to_string(),
                        Value::String(format!("cannot re-execute tests: {exc}")),
                    );
                    test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                }
                Ok(r) => {
                    let result_line = py_splitlines(&r.stdout, false)
                        .iter()
                        .rev()
                        .find(|line| line.starts_with("test result:"))
                        .cloned()
                        .unwrap_or_default();
                    let (out_tail, out_cut) = response_tail(&r.stdout);
                    let (err_tail, err_cut) = response_tail(&r.stderr);
                    let (status, note) = if r.timed_out {
                        (
                            "INCONCLUSIVE".to_string(),
                            Some(format!(
                                "test suite exceeded {}s gate timeout \u{2014} not re-executed to completion",
                                kernel.gate_timeout
                            )),
                        )
                    } else if r.returncode != 0 {
                        ("FAIL".to_string(), None)
                    } else {
                        ("PASS".to_string(), None)
                    };
                    test_status = status.clone();
                    test_check.insert("status".to_string(), Value::String(status));
                    test_check.insert("argv".to_string(), Value::from(r.argv.clone()));
                    test_check.insert("returncode".to_string(), Value::from(r.returncode));
                    test_check.insert("timed_out".to_string(), Value::Bool(r.timed_out));
                    test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                    test_check.insert(
                        "result_line".to_string(),
                        Value::String(if !result_line.is_empty() {
                            result_line
                        } else if r.timed_out {
                            "(timed out)".to_string()
                        } else {
                            "(no 'test result:' line in stdout)".to_string()
                        }),
                    );
                    test_check.insert("stdout_tail".to_string(), Value::String(out_tail));
                    test_check.insert("stderr_tail".to_string(), Value::String(err_tail));
                    test_check.insert(
                        "output_truncated".to_string(),
                        Value::Bool(out_cut || err_cut),
                    );
                    test_check.insert(
                        "raw_output".to_string(),
                        Value::String("full output in provenance.commands".to_string()),
                    );
                    if let Some(note) = note {
                        test_check.insert("note".to_string(), Value::String(note));
                    }
                }
            }
        } else if root.join("pyproject.toml").exists() {
            let argv = vec![
                "uv".to_string(),
                "run".to_string(),
                "pytest".to_string(),
                "tests/".to_string(),
                "-q".to_string(),
            ];
            match kernel.run_argv(
                &argv,
                &mut receipts,
                Some(&root_str),
                Some(kernel.gate_timeout),
                Some(&child_env),
            ) {
                Err(exc) => {
                    test_status = "INCONCLUSIVE".to_string();
                    test_check.insert("status".to_string(), Value::String(test_status.clone()));
                    test_check.insert(
                        "note".to_string(),
                        Value::String(format!("cannot re-execute tests: {exc}")),
                    );
                    test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                }
                Ok(r) => {
                    if r.stderr.contains("Failed to spawn") {
                        let (out_tail, out_cut) = response_tail(&r.stdout);
                        let (err_tail, err_cut) = response_tail(&r.stderr);
                        test_status = "INCONCLUSIVE".to_string();
                        test_check.insert("status".to_string(), Value::String(test_status.clone()));
                        test_check.insert(
                            "note".to_string(),
                            Value::String(
                                "pytest not installed in project environment \u{2014} tests were NOT re-executed"
                                    .to_string(),
                            ),
                        );
                        test_check.insert("argv".to_string(), Value::from(r.argv.clone()));
                        test_check.insert("returncode".to_string(), Value::from(r.returncode));
                        test_check.insert("timed_out".to_string(), Value::Bool(r.timed_out));
                        test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                        test_check.insert("stdout_tail".to_string(), Value::String(out_tail));
                        test_check.insert("stderr_tail".to_string(), Value::String(err_tail));
                        test_check.insert(
                            "output_truncated".to_string(),
                            Value::Bool(out_cut || err_cut),
                        );
                        test_check.insert(
                            "raw_output".to_string(),
                            Value::String("full output in provenance.commands".to_string()),
                        );
                    } else if r.timed_out {
                        let (out_tail, out_cut) = response_tail(&r.stdout);
                        let (err_tail, err_cut) = response_tail(&r.stderr);
                        test_status = "INCONCLUSIVE".to_string();
                        test_check.insert("status".to_string(), Value::String(test_status.clone()));
                        test_check.insert(
                            "note".to_string(),
                            Value::String(format!(
                                "test suite exceeded {}s gate timeout \u{2014} not re-executed to completion",
                                kernel.gate_timeout
                            )),
                        );
                        test_check.insert("argv".to_string(), Value::from(r.argv.clone()));
                        test_check.insert("returncode".to_string(), Value::from(r.returncode));
                        test_check.insert("timed_out".to_string(), Value::Bool(r.timed_out));
                        test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                        test_check.insert(
                            "result_line".to_string(),
                            Value::String("(timed out)".to_string()),
                        );
                        test_check.insert("stdout_tail".to_string(), Value::String(out_tail));
                        test_check.insert("stderr_tail".to_string(), Value::String(err_tail));
                        test_check.insert(
                            "output_truncated".to_string(),
                            Value::Bool(out_cut || err_cut),
                        );
                        test_check.insert(
                            "raw_output".to_string(),
                            Value::String("full output in provenance.commands".to_string()),
                        );
                    } else {
                        let result_line = py_splitlines(&r.stdout, false)
                            .iter()
                            .rev()
                            .find(|line| {
                                let trimmed = line.trim();
                                !trimmed.is_empty()
                                    && (trimmed.contains("passed")
                                        || trimmed.contains("failed")
                                        || trimmed.contains("error")
                                        || trimmed.contains("no tests ran"))
                            })
                            .map(|line| line.trim().to_string())
                            .unwrap_or_default();
                        let (out_tail, out_cut) = response_tail(&r.stdout);
                        let (err_tail, err_cut) = response_tail(&r.stderr);
                        let has_failed =
                            result_line.contains("failed") || result_line.contains("error");
                        let status = if r.returncode != 0 || has_failed {
                            "FAIL"
                        } else {
                            "PASS"
                        };
                        test_status = status.to_string();
                        test_check.insert("status".to_string(), Value::String(status.to_string()));
                        test_check.insert("argv".to_string(), Value::from(r.argv.clone()));
                        test_check.insert("returncode".to_string(), Value::from(r.returncode));
                        test_check.insert("timed_out".to_string(), Value::Bool(r.timed_out));
                        test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
                        test_check.insert(
                            "result_line".to_string(),
                            Value::String(if result_line.is_empty() {
                                "(no summary line in stdout)".to_string()
                            } else {
                                result_line
                            }),
                        );
                        test_check.insert("stdout_tail".to_string(), Value::String(out_tail));
                        test_check.insert("stderr_tail".to_string(), Value::String(err_tail));
                        test_check.insert(
                            "output_truncated".to_string(),
                            Value::Bool(out_cut || err_cut),
                        );
                        test_check.insert(
                            "raw_output".to_string(),
                            Value::String("full output in provenance.commands".to_string()),
                        );
                    }
                }
            }
        } else {
            test_status = "INCONCLUSIVE".to_string();
            test_check.insert("status".to_string(), Value::String(test_status.clone()));
            test_check.insert(
                "note".to_string(),
                Value::String(format!(
                    "no Cargo.toml or pyproject.toml in {}; no recognized build system \u{2014} tests were NOT re-executed. No success is claimed.",
                    root.to_string_lossy()
                )),
            );
            test_check.insert("env_scrubbed".to_string(), Value::Bool(true));
        }
    }

    let mut claims_check: Option<Map<String, Value>> = None;
    let mut claim_items: Vec<(String, String, String)> = Vec::new();
    if let Some(claims_list) = parsed_claims {
        let mut results: Vec<Value> = Vec::new();
        let mut any_failed = false;
        for claim in &claims_list {
            let argv = vec!["sh".to_string(), "-c".to_string(), claim.command.clone()];
            let root_str = root.to_string_lossy().into_owned();
            let r = kernel.run_argv(
                &argv,
                &mut receipts,
                Some(&root_str),
                Some(kernel.gate_timeout),
                None,
            )?;
            let combined = format!("{}{}", r.stdout, r.stderr);
            let found = combined.contains(&claim.expected_substring);
            let ok = found && !r.timed_out;
            let (out_tail, _) = response_tail(&r.stdout);
            let (err_tail, _) = response_tail(&r.stderr);
            let status = if ok { "PASS" } else { "FAIL" };
            if !ok {
                any_failed = true;
                claim_items.push((
                    claim.command.clone(),
                    claim.expected_substring.clone(),
                    status.to_string(),
                ));
            }
            let mut entry = Map::new();
            entry.insert("command".to_string(), Value::String(claim.command.clone()));
            entry.insert(
                "expected_substring".to_string(),
                Value::String(claim.expected_substring.clone()),
            );
            entry.insert("status".to_string(), Value::String(status.to_string()));
            entry.insert("returncode".to_string(), Value::from(r.returncode));
            entry.insert("timed_out".to_string(), Value::Bool(r.timed_out));
            entry.insert("stdout_tail".to_string(), Value::String(out_tail));
            entry.insert("stderr_tail".to_string(), Value::String(err_tail));
            entry.insert(
                "raw_output".to_string(),
                Value::String("full output in provenance.commands".to_string()),
            );
            if !ok {
                entry.insert(
                    "note".to_string(),
                    Value::String(
                        if r.timed_out {
                            "timed out \u{2014} claim could not be verified"
                        } else {
                            "expected substring not found in the re-executed output; the actual output is recorded here and in provenance.commands."
                        }
                        .to_string(),
                    ),
                );
            }
            results.push(Value::Object(entry));
        }
        let status = if any_failed { "FAIL" } else { "PASS" };
        let mut cc = Map::new();
        cc.insert("status".to_string(), Value::String(status.to_string()));
        cc.insert("results".to_string(), Value::Array(results));
        claims_check = Some(cc);
    }

    let mut checks = Map::new();
    checks.insert("banned_scan".to_string(), Value::Object(scan_check));
    checks.insert(
        "test_reexecution".to_string(),
        Value::Object(test_check.clone()),
    );
    if let Some(cc) = &claims_check {
        checks.insert("claims".to_string(), Value::Object(cc.clone()));
    }
    let mut statuses = vec![scan_status.clone(), test_status.clone()];
    if let Some(cc) = &claims_check {
        if let Some(status) = cc.get("status").and_then(Value::as_str) {
            statuses.push(status.to_string());
        }
    }
    let verdict = if statuses.iter().any(|s| s == "FAIL") {
        "FAIL"
    } else if statuses.iter().any(|s| s == "INCONCLUSIVE") {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };

    let mut failures: Vec<Value> = Vec::new();
    for hit in &scan_hits {
        let line_disp = hit
            .line
            .map(|n| n.to_string())
            .unwrap_or_else(|| "None".to_string());
        failures.push(Value::String(format!(
            "banned pattern {} at {}:{line_disp}",
            python_repr(&hit.pattern),
            hit.file
        )));
    }
    if test_status == "FAIL" {
        let argv_joined = test_check
            .get("argv")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let cmd_str = if argv_joined.is_empty() {
            "test re-execution".to_string()
        } else {
            argv_joined
        };
        let returncode = test_check
            .get("returncode")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let timed_out = test_check
            .get("timed_out")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result_line = test_check
            .get("result_line")
            .and_then(Value::as_str)
            .unwrap_or("");
        failures.push(Value::String(format!(
            "{cmd_str} failed (rc={returncode}{}): {result_line}",
            if timed_out { ", timed out" } else { "" }
        )));
    }
    for (command, expected, status) in &claim_items {
        if status == "FAIL" {
            failures.push(Value::String(format!(
                "claim failed: {} did not produce {}",
                python_repr(command),
                python_repr(expected)
            )));
        }
    }

    let mut payload = Map::new();
    payload.insert(
        "path".to_string(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    payload.insert("verdict".to_string(), Value::String(verdict.to_string()));
    payload.insert(
        "verdict_tiers".to_string(),
        Value::String("PASS / FAIL / INCONCLUSIVE \u{2014} no other tiers exist".to_string()),
    );
    payload.insert("checks".to_string(), Value::Object(checks));
    payload.insert("failures".to_string(), Value::Array(failures));
    payload.insert("env_scrubbed".to_string(), Value::Bool(true));
    payload.insert(
        "note".to_string(),
        Value::String(
            "deterministic floor only: mechanical scan + re-executed tests + re-executed claims. A PASS here is necessary, not sufficient \u{2014} the LLM auditor pair is a later phase."
                .to_string(),
        ),
    );
    Ok(make_response(
        "audit_deliverables",
        Value::Object(payload),
        receipts,
        kernel.dbs(),
        kernel.git_head.clone(),
        budget,
    ))
}
