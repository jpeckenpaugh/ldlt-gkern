//! Real integration tests for the Phase 3 host and both runners.
//!
//! These tests use the built binary, the real Node runtime with the contract
//! permission flags, the repo venv Python 3.15 runtime, real temp workspaces,
//! real subprocesses and the Phase 2 Kernel. Nothing in production behavior is
//! mocked. A process-wide lock keeps the process-table orphan probes reliable.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_gkh-code-mode-host")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repo root")
}

fn runtimes_dir() -> PathBuf {
    repo_root().join("phase3").join("runtimes")
}

fn python_path() -> PathBuf {
    if let Ok(value) = std::env::var("GKH_PYTHON") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    repo_root()
        .join("grounded-kernel")
        .join(".venv")
        .join("bin")
        .join("python")
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn node_path() -> PathBuf {
    if let Ok(value) = std::env::var("GKH_NODE") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    find_on_path("node").expect("node must be on PATH (or set GKH_NODE)")
}

fn default_limits() -> Value {
    json!({
        "per_call_budget": 1200,
        "wall_timeout_ms": 10000,
        "output_cap_bytes": 16384,
        "max_k_calls": 32,
        "max_source_bytes": 65536,
        "max_frame_bytes": 1048576
    })
}

fn scenario(
    id: &str,
    language: &str,
    steps: Value,
    files: Value,
    executables: Value,
    limits: Value,
) -> Value {
    json!({
        "schema_version": "gkh-codemode-input/1.0",
        "id": id,
        "language": language,
        "workspace": {
            "name": "ws",
            "files": files,
            "executables": executables
        },
        "session": {"session_id": "s1"},
        "limits": limits,
        "steps": steps
    })
}

fn js_scenario(id: &str, source: &str) -> Value {
    scenario(
        id,
        "javascript",
        json!([{"kind": "execute", "source": source}]),
        json!({}),
        json!({}),
        default_limits(),
    )
}

fn py_scenario(id: &str, source: &str) -> Value {
    scenario(
        id,
        "python",
        json!([{"kind": "execute", "source": source}]),
        json!({}),
        json!({}),
        default_limits(),
    )
}

struct HostRun {
    code: i32,
    stdout: String,
    stderr: String,
    result: Option<Value>,
}

fn run_host(input: &Value, output_to_file: bool) -> HostRun {
    let temp = tempfile::tempdir().expect("tempdir");
    let input_path = temp.path().join("input.json");
    fs::write(
        &input_path,
        serde_json::to_vec(input).expect("serialize input"),
    )
    .expect("write input");
    let result_path = temp.path().join("result.json");
    let mut command = Command::new(bin());
    command
        .arg("run")
        .arg("--input")
        .arg(&input_path)
        .arg("--node")
        .arg(node_path())
        .arg("--python")
        .arg(python_path())
        .arg("--runtimes-dir")
        .arg(runtimes_dir());
    if output_to_file {
        command.arg("--output").arg(&result_path);
    }
    let output = command.output().expect("run host");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let result = if output.status.success() {
        let bytes = if output_to_file {
            fs::read(&result_path).expect("read result file")
        } else {
            output.stdout.clone()
        };
        Some(serde_json::from_slice(&bytes).expect("valid result JSON"))
    } else {
        None
    };
    HostRun {
        code: output.status.code().unwrap_or(-1),
        stdout,
        stderr,
        result,
    }
}

fn run_ok(input: &Value) -> Value {
    let run = run_host(input, true);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stdout.is_empty(),
        "stdout must be empty when --output is used"
    );
    run.result.expect("result")
}

fn run_err(input: &Value) -> HostRun {
    let run = run_host(input, true);
    assert_eq!(
        run.code, 2,
        "expected harness error exit 2; stderr: {}",
        run.stderr
    );
    assert!(
        run.result.is_none(),
        "harness errors must not write result JSON"
    );
    assert!(
        run.stdout.is_empty(),
        "harness errors must not write stdout"
    );
    run
}

fn step(result: &Value, index: usize) -> &Value {
    &result["steps"][index]
}

fn responses(result: &Value, index: usize) -> &Vec<Value> {
    step(result, index)["responses"]
        .as_array()
        .expect("responses")
}

fn verbs(result: &Value, index: usize) -> Vec<String> {
    responses(result, index)
        .iter()
        .map(|response| response["verb"].as_str().unwrap_or("").to_string())
        .collect()
}

fn roots_from_result(result: &Value) -> (String, String) {
    for step in result["steps"].as_array().expect("steps") {
        let Some(responses) = step.get("responses").and_then(Value::as_array) else {
            continue;
        };
        for response in responses {
            let Some(commands) = response
                .get("provenance")
                .and_then(|p| p.get("commands"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for receipt in commands {
                if let Some(cwd) = receipt.get("cwd").and_then(Value::as_str) {
                    let workspace = PathBuf::from(cwd);
                    let temp = workspace.parent().expect("workspace parent");
                    return (
                        temp.to_string_lossy().into_owned(),
                        workspace.to_string_lossy().into_owned(),
                    );
                }
            }
        }
    }
    panic!("result has no receipt cwd to derive temp root");
}

fn normalize_string(text: &str, temp_root: &str, workspace: &str) -> String {
    text.replace(workspace, "<WS>").replace(temp_root, "<TMP>")
}

fn normalize_value(value: &Value, temp_root: &str, workspace: &str) -> Value {
    match value {
        Value::String(text) => Value::String(normalize_string(text, temp_root, workspace)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| normalize_value(item, temp_root, workspace))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                out.insert(key.clone(), normalize_value(item, temp_root, workspace));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn normalized_payloads(result: &Value) -> Vec<Vec<Value>> {
    let (temp_root, workspace) = roots_from_result(result);
    result["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| {
            step.get("responses")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|response| {
                            normalize_value(&response["payload"], &temp_root, &workspace)
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn ps_lines() -> Vec<String> {
    let output = Command::new("ps")
        .args(["-axo", "command="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn runner_process_count() -> usize {
    let dir = runtimes_dir().to_string_lossy().into_owned();
    ps_lines()
        .iter()
        .filter(|line| {
            line.contains(&format!("{dir}/js_runner.js"))
                || line.contains(&format!("{dir}/python_runner.js"))
        })
        .count()
}

fn assert_no_marker(marker: &str) {
    let leaked: Vec<String> = ps_lines()
        .into_iter()
        .filter(|line| line.contains(marker) && !line.contains("integration::"))
        .collect();
    assert!(leaked.is_empty(), "orphan process(es): {leaked:?}");
}

fn assert_receipt_valid(receipt: &Value) {
    let parsed = gkh_core_rs::receipts::CommandReceipt::from_value(receipt)
        .expect("receipt parses as a Phase 2 CommandReceipt");
    assert!(
        parsed.is_seal_valid(),
        "receipt seal invalid for {:?}",
        receipt.get("argv")
    );
}

fn expected_sealed_audit_receipts(responses: &[Value]) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for response in responses {
        for receipt in response["provenance"]["commands"]
            .as_array()
            .expect("response commands")
        {
            let parsed =
                gkh_core_rs::receipts::CommandReceipt::from_value(receipt).expect("receipt parses");
            let audit = if parsed.sha256.is_empty() {
                parsed.seal("").to_value()
            } else {
                parsed.to_value()
            };
            let sha = audit["sha256"].as_str().unwrap().to_string();
            if seen.insert(sha) {
                out.push(audit);
            }
        }
    }
    out
}

fn assert_snapshot_hash(snapshot_file: &Value, expected_text: &str) {
    assert_eq!(snapshot_file["encoding"], "utf8");
    assert_eq!(snapshot_file["text"], expected_text);
    let bytes = expected_text.as_bytes();
    assert_eq!(snapshot_file["size"].as_u64().unwrap(), bytes.len() as u64);
    assert_eq!(snapshot_file["sha256"], sha256_hex(bytes));
}

// ---------------------------------------------------------------------------
// CLI / extraction / harness errors
// ---------------------------------------------------------------------------

#[test]
fn version_extract_cli_and_harness_error_shape() {
    let _guard = lock();
    let output = Command::new(bin()).arg("--version").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "gkh-code-mode-host 0.1.0 (gkh-codemode/1.0)\n"
    );
    assert!(output.stderr.is_empty());

    let cases: Vec<(&str, &str, &str, &str, Option<&str>)> = vec![
        ("javascript", "```js\nconsole.log(1)\n```", "extracted", "fence_language", Some("console.log(1)")),
        ("js", "```javascript\nconsole.log(1)\n```", "extracted", "fence_language", Some("console.log(1)")),
        ("python", "```python\nprint(1)\n```", "extracted", "fence_language", Some("print(1)")),
        ("javascript", "```\nconsole.log(2)\n```", "extracted", "fence_generic", Some("console.log(2)")),
        ("python", "```\nprint(2)\n```", "extracted", "fence_generic", Some("print(2)")),
        ("javascript", "console.log(3);", "extracted", "bare", Some("console.log(3);")),
        ("python", "print(3)", "extracted", "bare", Some("print(3)")),
        ("javascript", "DONE", "none", "none", None),
        ("javascript", "UNKNOWN", "none", "none", None),
        ("javascript", "hello", "none", "none", None),
        ("javascript", "\"literal\"", "none", "none", None),
        ("python", "hello", "none", "none", None),
        ("python", "123", "none", "none", None),
        ("javascript", "This is an explanation, not code.", "none", "none", None),
        ("javascript", "```rust\nfn main() {}\n```", "none", "none", None),
        (
            "javascript",
            "<tool_call><function=k.read><parameter=path>a</parameter></function></tool_call>",
            "none",
            "none",
            None,
        ),
        ("javascript", "```python\nprint(1)\n```", "none", "none", None),
        ("python", "```js\nconsole.log(1)\n```", "none", "none", None),
        (
            "javascript",
            "```js\nconst = ;\n```\ntext\n```js\nconsole.log('ok')\n```",
            "extracted",
            "fence_language",
            Some("console.log('ok')"),
        ),
        (
            "python",
            "```python\ndef (:\n```\n```python\nprint('ok')\n```",
            "extracted",
            "fence_language",
            Some("print('ok')"),
        ),
        ("python", "```python\ndef (:\n```", "none", "none", None),
        (
            "javascript",
            "```js\nconsole.log(\"before\")\n```\n[HARNESS RULE intervention]\n```js\nconsole.log(\"after\")\n```",
            "extracted",
            "fence_language",
            Some("console.log(\"after\")"),
        ),
    ];

    for (language, text, expected_status, expected_method, expected_code) in cases {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("snippet.txt");
        fs::write(&input, text).unwrap();
        let output_path = temp.path().join("extract.json");
        let output = Command::new(bin())
            .env("GKH_NODE", node_path())
            .env("GKH_PYTHON", python_path())
            .env("GKH_RUNTIMES_DIR", runtimes_dir())
            .arg("extract")
            .arg("--language")
            .arg(language)
            .arg("--input")
            .arg(&input)
            .arg("--output")
            .arg(&output_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "extract failed for {text:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(value["schema_version"], "gkh-codemode-extract/1.0");
        assert_eq!(value["status"], expected_status, "text {text:?}");
        assert_eq!(value["method"], expected_method, "text {text:?}");
        assert_eq!(
            value["code"],
            expected_code.map(Value::from).unwrap_or(Value::Null)
        );
        assert!(value.get("error").is_some());
    }

    let plugin_input = js_scenario("plugins", "console.log(1)");
    let mut plugin_input = plugin_input;
    plugin_input["allow_plugins"] = json!(true);
    let run = run_err(&plugin_input);
    assert!(run.stderr.contains("UnsupportedFeature"), "{}", run.stderr);
    assert!(run
        .stderr
        .starts_with("gkh-code-mode-host: harness error: "));

    let mut invalid = js_scenario("badstep", "console.log(1)");
    invalid["steps"] = json!([{
        "kind": "execute",
        "source": "console.log(1)",
        "response_text": "```js\nconsole.log(1)\n```"
    }]);
    let run = run_err(&invalid);
    assert!(run.stderr.contains("exactly one"));

    let mut too_large_step = js_scenario("badlimit", "console.log(1)");
    too_large_step["steps"] = json!([{
        "kind": "execute",
        "source": "console.log(1)",
        "wall_timeout_ms": 20000
    }]);
    let run = run_err(&too_large_step);
    assert!(run.stderr.contains("exceeds limits.wall_timeout_ms"));

    // stdout is a valid result when --output is omitted/-.
    let input = js_scenario("stdout", "console.log(1)");
    let run = run_host(&input, false);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!run.stdout.is_empty());
    assert!(run.stdout.ends_with('\n'));
    let parsed: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(parsed["scenario_id"], "stdout");
}

#[test]
fn extract_only_steps_and_response_text_execution() {
    let _guard = lock();
    let mut input = scenario(
        "extract_only",
        "javascript",
        json!([
            {"kind": "extract", "response_text": "```js\nconsole.log(1)\n```"},
            {"kind": "extract", "response_text": "prose only"}
        ]),
        json!({"a.txt": "hi\n"}),
        json!({}),
        default_limits(),
    );
    input["workspace"]["files"] = json!({"a.txt": "hi\n"});
    let result = run_ok(&input);
    assert_eq!(result["status"], "ok");
    assert_eq!(step(&result, 0)["status"], "extracted");
    assert_eq!(step(&result, 0)["method"], "fence_language");
    assert_eq!(step(&result, 1)["status"], "none");
    assert_eq!(step(&result, 1)["code"], Value::Null);
    assert_eq!(result["totals"]["k_calls"], 0);
    assert_eq!(result["totals"]["receipt_count"], 0);
    assert_eq!(result["totals"]["output_bytes"], 0);
    assert_eq!(
        result["snapshot"]["workspace_files"]["a.txt"]["text"],
        "hi\n"
    );

    let input = scenario(
        "response_text_exec",
        "javascript",
        json!([{
            "kind": "execute",
            "response_text": "Preamble\n```js\nconsole.log((await k.status()).ok)\n```\nPostamble"
        }]),
        json!({}),
        json!({}),
        default_limits(),
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(step(&result, 0)["extraction"]["method"], "fence_language");
    assert_eq!(
        step(&result, 0)["source_executed"],
        "console.log((await k.status()).ok)"
    );
    assert_eq!(step(&result, 0)["stdout"], "true\n");

    let input = scenario(
        "response_text_none",
        "javascript",
        json!([
            {"kind": "execute", "response_text": "I am done. DONE"},
            {"kind": "execute", "source": "console.log('alive')"}
        ]),
        json!({}),
        json!({}),
        default_limits(),
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "error");
    assert_eq!(step(&result, 0)["error"]["class"], "ExtractionError");
    assert_eq!(step(&result, 0)["error"]["phase"], "extract");
    assert_eq!(step(&result, 0)["extraction"]["method"], "none");
    assert_eq!(step(&result, 0)["source_executed"], Value::Null);
    assert_eq!(step(&result, 0)["killed"], false);
    assert_eq!(step(&result, 1)["status"], "ok");
    assert_eq!(step(&result, 1)["stdout"], "alive\n");
}

// ---------------------------------------------------------------------------
// Core verb parity + multi-call persistence/snapshot
// ---------------------------------------------------------------------------

#[test]
fn js_python_core_verb_parity_and_persistence() {
    let _guard = lock();
    let files = json!({
        "f.txt": "alpha\nbeta\n",
        "a.py": "needle = 1\n",
        "tests/test_a.py": "needle test\n",
        "b.txt": "nothing\n"
    });
    let executables = json!({"ok.sh": "#!/bin/sh\nprintf 'ok\\n'\n"});
    let js_source = r#"
const r = await k.read("f.txt", {start_line: 1, end_line: 2});
const w = await k.write("src/out.txt", "hello\n");
const p = await k.patch("f.txt", "beta", "BETA");
const e = await k.edit("src/out.txt", {search: "hello", replace: "HELLO"});
const x = await k.exec(["sh", "ok.sh"]);
const s = await k.search("needle");
const st = await k.status();
console.log(r.payload.content, w.payload.written, p.payload.patched,
            e.payload.patched, x.payload.returncode, s.payload.match_count,
            st.payload.verbs_available.length);
"#;
    let py_source = r#"
r = k.read("f.txt", start_line=1, end_line=2)
w = k.write("src/out.txt", "hello\n")
p = k.patch("f.txt", "beta", "BETA")
e = k.edit("src/out.txt", search="hello", replace="HELLO")
x = k.exec(["sh", "ok.sh"])
s = k.search("needle")
st = k.status()
print(r.payload.content, w.payload.written, p.payload.patched,
      e.payload.patched, x.payload.returncode, s.payload.match_count,
      len(st.payload.verbs_available))
"#;
    let js = scenario(
        "parity_js",
        "javascript",
        json!([
            {"kind": "execute", "source": js_source},
            {"kind": "execute", "source": "const a=await k.audit_deliverables('.', {claims: [{command: 'printf gkh-claim-ok', expected_substring: 'gkh-claim-ok'}], scan_scope: 'repo'}); console.log(a.payload.verdict, a.payload.checks.claims.status);"}
        ]),
        files.clone(),
        executables.clone(),
        default_limits(),
    );
    let py = scenario(
        "parity_py",
        "python",
        json!([
            {"kind": "execute", "source": py_source},
            {"kind": "execute", "source": "a=k.audit_deliverables('.', claims=[{'command': 'printf gkh-claim-ok', 'expected_substring': 'gkh-claim-ok'}], scan_scope='repo'); print(a.payload.verdict, a.payload.checks.claims.status)"}
        ]),
        files,
        executables,
        default_limits(),
    );
    let js_result = run_ok(&js);
    let py_result = run_ok(&py);
    assert_eq!(js_result["status"], "ok");
    assert_eq!(py_result["status"], "ok");
    assert_eq!(
        verbs(&js_result, 0),
        vec!["read", "write", "patch", "edit", "exec", "search", "status"]
    );
    assert_eq!(verbs(&py_result, 0), verbs(&js_result, 0));
    assert_eq!(verbs(&js_result, 1), vec!["audit_deliverables"]);
    assert_eq!(verbs(&py_result, 1), verbs(&js_result, 1));
    assert_eq!(
        normalized_payloads(&js_result),
        normalized_payloads(&py_result)
    );

    for result in [&js_result, &py_result] {
        let status_response = &responses(result, 0)[6];
        let status_payload = &status_response["payload"];
        assert_eq!(status_response["budget"], 1200);
        assert_eq!(status_response["truncated"], false);
        assert_eq!(status_payload["project"], "ws");
        assert_eq!(status_payload["git_head"], Value::Null);
        assert_eq!(
            status_payload["verbs_available"].as_array().unwrap().len(),
            65
        );
        assert_eq!(step(result, 0)["call_count"], 7);
        assert_eq!(step(result, 0)["host_errors"], json!([]));
        assert_eq!(step(result, 1)["call_count"], 1);
        assert_eq!(step(result, 1)["status"], "ok");
        assert_eq!(
            step(result, 0)["observation_token_estimate"],
            responses(result, 0)
                .iter()
                .map(|r| r["token_estimate"].as_u64().unwrap())
                .sum::<u64>()
        );
        assert_snapshot_hash(
            &result["snapshot"]["workspace_files"]["f.txt"],
            "alpha\nBETA\n",
        );
        assert_snapshot_hash(
            &result["snapshot"]["workspace_files"]["src/out.txt"],
            "HELLO\n",
        );
        assert_eq!(
            result["snapshot"]["workspace_files"]["ok.sh"]["text"],
            "#!/bin/sh\nprintf 'ok\\n'\n"
        );
        assert_eq!(result["totals"]["k_calls"], 8);
        assert_eq!(result["totals"]["receipt_count"], 7);
        assert_eq!(
            result["totals"]["output_bytes"],
            step(result, 0)["output_bytes"].as_u64().unwrap()
                + step(result, 1)["output_bytes"].as_u64().unwrap()
        );
        for step_index in [0usize, 1] {
            let audit_receipts = step(result, step_index)["receipts"]
                .as_array()
                .expect("step receipts");
            for receipt in audit_receipts {
                assert_receipt_valid(receipt);
                assert!(!receipt["sha256"].as_str().unwrap_or("").is_empty());
            }
            let expected = expected_sealed_audit_receipts(responses(result, step_index));
            assert_eq!(
                step(result, step_index)["receipts"],
                Value::Array(expected),
                "sealed audit dedup/order"
            );
        }

        // In-process Phase 2 read/write/patch/edit response receipts remain
        // unsealed in responses[]; only the audit copies are sealed.
        let first_step_receipts = step(result, 0)["receipts"].as_array().unwrap();
        assert_eq!(first_step_receipts.len(), 6);
        for (response_index, audit_receipt) in first_step_receipts.iter().take(4).enumerate() {
            let original = &responses(result, 0)[response_index]["provenance"]["commands"][0];
            assert_eq!(original["sha256"], "");
            assert_eq!(original["prev_sha256"], "");
            assert_ne!(audit_receipt["sha256"], "");
            assert_receipt_valid(audit_receipt);
        }
        let distinct: std::collections::HashSet<&str> = first_step_receipts
            .iter()
            .map(|receipt| receipt["sha256"].as_str().unwrap())
            .collect();
        assert_eq!(distinct.len(), first_step_receipts.len());
    }

    // Runtime identity and exact security-relevant launch flags.
    assert_eq!(js_result["runtime"]["kind"], "node");
    assert_eq!(js_result["runtime"]["permission_model"], true);
    let js_flags: Vec<&str> = js_result["runtime"]["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(js_flags[0], "--permission");
    assert!(js_flags[1].starts_with("--allow-fs-read="));
    assert!(js_flags[1].ends_with("/phase3/runtimes"));
    assert!(!js_flags
        .iter()
        .any(|flag| flag.contains("--allow-fs-write")));
    assert!(!js_flags
        .iter()
        .any(|flag| flag.contains("--allow-child-process")));
    assert_eq!(py_result["runtime"]["kind"], "python");
    assert_eq!(py_result["runtime"]["permission_model"], false);
    assert_eq!(py_result["runtime"]["flags"][0], "-I");
    assert_eq!(py_result["runtime"]["flags"][1], "-B");

    // Cross-step workspace persistence (JS + Python).
    for (id, language, source1, source2) in [
        (
            "persist_js",
            "javascript",
            "await k.write('state.txt', 'v1\\n'); console.log('w');",
            "const r=await k.read('state.txt'); console.log(r.payload.content); await k.edit('state.txt', {search:'v1', replace:'v2'});",
        ),
        (
            "persist_py",
            "python",
            "k.write('state.txt', 'v1\\n'); print('w')",
            "r=k.read('state.txt'); print(r.payload.content); k.edit('state.txt', search='v1', replace='v2')",
        ),
    ] {
        let input = scenario(
            id,
            language,
            json!([
                {"kind": "execute", "source": source1},
                {"kind": "execute", "source": source2}
            ]),
            json!({}),
            json!({}),
            default_limits(),
        );
        let result = run_ok(&input);
        assert_eq!(result["status"], "ok");
        assert_eq!(result["session"]["session_id"], "s1");
        assert_eq!(
            result["snapshot"]["workspace_files"]["state.txt"]["text"],
            "v2\n"
        );
        assert_snapshot_hash(
            &result["snapshot"]["workspace_files"]["state.txt"],
            "v2\n",
        );
        assert_eq!(result["totals"]["k_calls"], 3);
    }
}

// ---------------------------------------------------------------------------
// Whitelist / arguments / budget / call cap
// ---------------------------------------------------------------------------

#[test]
fn whitelist_unknown_verb_invalid_args_budget_and_call_cap() {
    let _guard = lock();
    let mut input = js_scenario(
        "whitelist",
        r#"
try { await k.status(); } catch (e) { console.log(e.name + "|" + e.class + "|" + e.code); }
const r = await k.read("a.txt");
console.log(r.payload.content);
"#,
    );
    input["workspace"]["files"] = json!({"a.txt": "hi\n"});
    input["allowed_verbs"] = json!(["read"]);
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(
        step(&result, 0)["stdout"],
        "KernelCallError|PermissionDenied|-32001\n1: hi\n"
    );
    assert_eq!(
        step(&result, 0)["host_errors"],
        json!([{
            "call_id": 1,
            "verb": "status",
            "class": "PermissionDenied",
            "message": "verb 'status' is not in allowed_verbs"
        }])
    );
    assert_eq!(responses(&result, 0).len(), 1);

    let input = js_scenario(
        "unknown_verb",
        r#"
try { await k.call("git_status", {}); } catch (e) { console.log(e.class); }
"#,
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(step(&result, 0)["stdout"], "UnknownVerb\n");
    assert_eq!(step(&result, 0)["host_errors"][0]["class"], "UnknownVerb");
    assert_eq!(
        step(&result, 0)["host_errors"][0]["message"],
        "unknown verb 'git_status'"
    );

    let input = js_scenario("unknown_verb_uncaught", "await k.call(\"git_status\", {});");
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "error");
    assert_eq!(step(&result, 0)["error"]["class"], "KernelCallError");
    assert_eq!(step(&result, 0)["error"]["phase"], "execute");
    assert_eq!(
        step(&result, 0)["error"]["message"],
        "UnknownVerb: unknown verb 'git_status'"
    );
    assert_eq!(responses(&result, 0).len(), 0);

    let input = py_scenario("missing_path", "k.call(\"read\", {})");
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "error");
    assert_eq!(
        step(&result, 0)["error"]["message"],
        "InvalidArguments: missing required argument 'path'"
    );
    assert_eq!(step(&result, 0)["host_errors"][0]["call_id"], 1);
    assert_eq!(step(&result, 0)["host_errors"][0]["verb"], "read");

    let input = js_scenario(
        "unknown_arg",
        "try { await k.call(\"read\", {path: \"a.txt\", nope: 1}); } catch (e) { console.log(e.class); }",
    );
    let mut input = input;
    input["workspace"]["files"] = json!({"a.txt": "hi\n"});
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(step(&result, 0)["stdout"], "InvalidArguments\n");
    assert_eq!(
        step(&result, 0)["host_errors"][0]["message"],
        "unknown argument 'nope'"
    );
    assert_eq!(responses(&result, 0).len(), 0);

    let mut input = js_scenario(
        "budget",
        r#"
try { await k.read("a.txt", {budget: 500}); } catch (e) { console.log(e.class); }
const r = await k.read("a.txt");
console.log(r.budget, r.truncated, r.payload.error === undefined);
"#,
    );
    let mut limits = default_limits();
    limits["per_call_budget"] = json!(64);
    input["limits"] = limits;
    input["workspace"]["files"] =
        json!({"a.txt": format!("{}\n", vec!["x".repeat(40); 200].join("\n"))});
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(
        step(&result, 0)["host_errors"],
        json!([{
            "call_id": 1,
            "verb": "read",
            "class": "BudgetExceeded",
            "message": "budget 500 exceeds per_call_budget 64"
        }])
    );
    assert_eq!(responses(&result, 0)[0]["verb"], "read");
    assert_eq!(responses(&result, 0)[0]["budget"], 64);
    assert_eq!(responses(&result, 0)[0]["truncated"], true);
    assert_eq!(step(&result, 0)["stdout"], "BudgetExceeded\n64 true true\n");

    let mut input = py_scenario(
        "max_calls",
        r#"
for i in range(3):
    try:
        k.status()
        print("ok")
    except Exception as e:
        print("err", e.kernel_class, e.code)
"#,
    );
    let mut limits = default_limits();
    limits["max_k_calls"] = json!(2);
    input["limits"] = limits;
    input["workspace"]["files"] = json!({"a.txt": "hi\n"});
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["call_count"], 3);
    assert_eq!(responses(&result, 0).len(), 2);
    assert_eq!(
        step(&result, 0)["host_errors"],
        json!([{
            "call_id": 3,
            "verb": "status",
            "class": "MaxCallsExceeded",
            "message": "max_k_calls 2 exceeded"
        }])
    );
    assert_eq!(
        step(&result, 0)["stdout"],
        "ok\nok\nerr MaxCallsExceeded -32005\n"
    );
}

// ---------------------------------------------------------------------------
// Syntax/runtime errors and restricted Python constructs
// ---------------------------------------------------------------------------

#[test]
fn syntax_runtime_errors_and_forbidden_constructs_keep_runner_alive() {
    let _guard = lock();
    let input = scenario(
        "js_errors",
        "javascript",
        json!([
            {"kind": "execute", "source": "const = ;"},
            {"kind": "execute", "source": "throw new TypeError(\"boom\")"},
            {"kind": "execute", "source": "console.log((await k.status()).ok)"}
        ]),
        json!({}),
        json!({}),
        default_limits(),
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "error");
    assert_eq!(step(&result, 0)["error"]["class"], "SyntaxError");
    assert_eq!(step(&result, 0)["killed"], false);
    assert_eq!(step(&result, 0)["source_executed"], "const = ;");
    assert_eq!(step(&result, 0)["responses"], json!([]));
    assert_eq!(step(&result, 0)["console"], json!([]));
    assert_eq!(step(&result, 1)["error"]["class"], "TypeError");
    assert_eq!(step(&result, 1)["error"]["message"], "boom");
    assert_eq!(step(&result, 1)["error"]["phase"], "execute");
    assert_eq!(step(&result, 2)["status"], "ok");
    assert_eq!(step(&result, 2)["stdout"], "true\n");

    let input = scenario(
        "py_errors",
        "python",
        json!([
            {"kind": "execute", "source": "def broken(:"},
            {"kind": "execute", "source": "1/0"},
            {"kind": "execute", "source": "import os\nprint(os.getcwd())"},
            {"kind": "execute", "source": "print(open(\"/etc/passwd\").read())"},
            {"kind": "execute", "source": "print(eval(\"1+1\"))"},
            {"kind": "execute", "source": "print(().__class__)"},
            {"kind": "execute", "source": "print(1)"}
        ]),
        json!({}),
        json!({}),
        default_limits(),
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["error"]["class"], "SyntaxError");
    assert_eq!(step(&result, 1)["error"]["class"], "ZeroDivisionError");
    for index in 2..=5 {
        assert_eq!(step(&result, index)["status"], "error");
        assert_eq!(step(&result, index)["error"]["class"], "ForbiddenConstruct");
        assert_eq!(step(&result, index)["error"]["phase"], "validate");
        assert_eq!(step(&result, index)["stdout"], "");
        assert_eq!(step(&result, index)["responses"], json!([]));
        assert_eq!(step(&result, index)["killed"], false);
    }
    assert_eq!(
        step(&result, 2)["error"]["message"],
        "import statements are forbidden"
    );
    assert_eq!(
        step(&result, 3)["error"]["message"],
        "forbidden name 'open'"
    );
    assert_eq!(
        step(&result, 4)["error"]["message"],
        "forbidden name 'eval'"
    );
    assert_eq!(
        step(&result, 5)["error"]["message"],
        "dunder access '__class__' is forbidden"
    );
    assert_eq!(step(&result, 6)["status"], "ok");
    assert_eq!(step(&result, 6)["stdout"], "1\n");
    assert_eq!(step(&result, 6)["killed"], false);

    // Restricted builtins still allow the documented whitelist.
    let input = py_scenario(
        "py_builtins",
        "print(len([1,2]), max(3,4), isinstance(\"x\", str))\nprint(\"x\", \"y\", sep=\"-\", end=\"!\")\nprint()",
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(step(&result, 0)["stdout"], "2 4 True\nx-y!\n");
}

#[test]
fn console_capture_caps_and_restricted_js_globals() {
    let _guard = lock();
    let input = js_scenario(
        "js_console",
        r#"
console.log("a", 1, true);
console.info("b");
console.debug("d");
console.warn("warn", {x: 1});
console.error("err");
"#,
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(
        step(&result, 0)["console"],
        json!([
            {"stream": "stdout", "text": "a 1 true\n"},
            {"stream": "stdout", "text": "b\n"},
            {"stream": "stdout", "text": "d\n"},
            {"stream": "stderr", "text": "warn {\"x\":1}\n"},
            {"stream": "stderr", "text": "err\n"}
        ])
    );
    assert_eq!(step(&result, 0)["stdout"], "a 1 true\nb\nd\n");
    assert_eq!(step(&result, 0)["stderr"], "warn {\"x\":1}\nerr\n");
    assert_eq!(step(&result, 0)["output_bytes"], 30);
    assert_eq!(step(&result, 0)["output_truncated"], false);
    assert_eq!(step(&result, 0)["receipts"], json!([]));

    let input = py_scenario(
        "py_console",
        "print(\"a\", 1, True)\nprint(\"x\", \"y\", sep=\"-\", end=\"!\")\nprint()",
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["stdout"], "a 1 True\nx-y!\n");
    assert_eq!(step(&result, 0)["stderr"], "");
    assert_eq!(
        step(&result, 0)["console"],
        json!([
            {"stream": "stdout", "text": "a 1 True\n"},
            {"stream": "stdout", "text": "x-y!"},
            {"stream": "stdout", "text": "\n"}
        ])
    );

    let mut input = js_scenario(
        "js_cap",
        "console.log(\"0123456789abcdefghij\"); console.log(\"more\");",
    );
    let mut limits = default_limits();
    limits["output_cap_bytes"] = json!(10);
    input["limits"] = limits;
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["stdout"], "0123456789");
    assert_eq!(step(&result, 0)["output_bytes"], 10);
    assert_eq!(step(&result, 0)["output_truncated"], true);
    assert_eq!(
        step(&result, 0)["console"],
        json!([{"stream": "stdout", "text": "0123456789"}])
    );

    let mut input = py_scenario("py_cap", "print(\"ééé\")");
    let mut limits = default_limits();
    limits["output_cap_bytes"] = json!(5);
    input["limits"] = limits;
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["stdout"], "éé");
    assert_eq!(step(&result, 0)["output_bytes"], 4);
    assert_eq!(step(&result, 0)["output_truncated"], true);

    let input = js_scenario(
        "js_globals",
        r#"
console.log([typeof require, typeof process, typeof fetch, typeof Buffer,
             typeof globalThis.process, typeof k].join("|"));
"#,
    );
    let result = run_ok(&input);
    assert_eq!(
        step(&result, 0)["stdout"],
        "undefined|undefined|undefined|undefined|undefined|object\n"
    );

    let input = scenario(
        "js_denials",
        "javascript",
        json!([
            {"kind": "execute", "source": "require('fs').readFileSync('a.txt','utf8')"},
            {"kind": "execute", "source": "require('child_process').execSync('true')"},
            {"kind": "execute", "source": "import('node:fs').then(()=>{})"},
            {"kind": "execute", "source": "fetch('http://127.0.0.1:1')"},
            {"kind": "execute", "source": "console.log('alive')"}
        ]),
        json!({"a.txt": "secret\n"}),
        json!({}),
        default_limits(),
    );
    let result = run_ok(&input);
    for index in 0..=3 {
        assert_eq!(step(&result, index)["status"], "error");
        assert_eq!(step(&result, index)["console"], json!([]));
        assert_eq!(step(&result, index)["responses"], json!([]));
    }
    assert_eq!(step(&result, 0)["error"]["class"], "ReferenceError");
    assert_eq!(step(&result, 1)["error"]["class"], "ReferenceError");
    assert_eq!(step(&result, 3)["error"]["class"], "ReferenceError");
    assert_eq!(step(&result, 4)["status"], "ok");
    assert_eq!(step(&result, 4)["stdout"], "alive\n");
}

#[test]
fn oversized_runner_frame_is_protocol_error_and_kills_group() {
    let _guard = lock();
    let before = runner_process_count();
    for (id, language, source) in [
        ("frame_js", "javascript", "console.log('x'.repeat(2000));"),
        ("frame_py", "python", "print('x' * 2000)"),
    ] {
        let mut limits = default_limits();
        limits["max_frame_bytes"] = json!(1024);
        limits["output_cap_bytes"] = json!(16384);
        let input = scenario(
            id,
            language,
            json!([{"kind": "execute", "source": source}]),
            json!({}),
            json!({}),
            limits,
        );
        let result = run_ok(&input);
        assert_eq!(result["status"], "error");
        assert_eq!(step(&result, 0)["status"], "error");
        assert_eq!(step(&result, 0)["error"]["class"], "ProtocolError");
        assert_eq!(step(&result, 0)["error"]["phase"], "execute");
        assert_eq!(step(&result, 0)["killed"], true);
        assert_eq!(step(&result, 0)["timed_out"], false);
        assert_eq!(step(&result, 0)["console"], json!([]));
        assert_eq!(step(&result, 0)["stdout"], "");
        assert!(step(&result, 0)["source_executed"].is_string());
    }
    assert_eq!(runner_process_count(), before);
}

// ---------------------------------------------------------------------------
// Timeouts, process-group kill, k.exec clamp, shutdown/no orphans
// ---------------------------------------------------------------------------

#[test]
fn infinite_loop_timeouts_kill_process_group_and_do_not_respawn() {
    let _guard = lock();
    let before = runner_process_count();
    for (id, language, source) in [
        ("timeout_js", "javascript", "while (true) {}"),
        ("timeout_py", "python", "while True:\n    pass"),
    ] {
        let mut limits = default_limits();
        limits["wall_timeout_ms"] = json!(1000);
        let input = scenario(
            id,
            language,
            json!([
                {"kind": "execute", "source": source, "wall_timeout_ms": 400},
                {"kind": "execute", "source": "console.log('after')"}
            ]),
            json!({}),
            json!({}),
            limits,
        );
        let started = Instant::now();
        let result = run_ok(&input);
        let elapsed = started.elapsed();
        assert_eq!(result["status"], "timeout", "{id}");
        assert_eq!(step(&result, 0)["status"], "timeout");
        assert_eq!(step(&result, 0)["timed_out"], true);
        assert_eq!(step(&result, 0)["killed"], true);
        assert_eq!(step(&result, 0)["error"]["class"], "TimeoutError");
        assert_eq!(step(&result, 0)["error"]["phase"], "execute");
        assert_eq!(step(&result, 0)["responses"], json!([]));
        let duration = step(&result, 0)["duration_ms"].as_u64().unwrap();
        assert!(
            (300..=800).contains(&duration),
            "{id} timeout duration {duration}"
        );
        assert!(
            elapsed < Duration::from_millis(400 + 1500),
            "{id} elapsed {elapsed:?}"
        );
        assert_eq!(step(&result, 1)["status"], "error");
        assert_eq!(step(&result, 1)["error"]["class"], "RuntimeTerminated");
        assert_eq!(step(&result, 1)["error"]["phase"], "execute");
        assert_eq!(step(&result, 1)["killed"], false);
        assert_eq!(step(&result, 1)["source_executed"], Value::Null);
        assert!(step(&result, 1)["duration_ms"].as_u64().unwrap() < 100);
    }
    assert_eq!(
        runner_process_count(),
        before,
        "runner process leaked after timeout"
    );
}

#[test]
fn exec_timeout_is_clamped_and_kernel_processes_are_killed() {
    let _guard = lock();
    let marker = format!("gkh-exec-orphan-{}", std::process::id());
    let source = format!(
        "await k.exec([\"sh\", \"-c\", \"sleep 30; : {marker}\"], {{timeout: 30}}); console.log(\"done\");"
    );
    let mut limits = default_limits();
    limits["wall_timeout_ms"] = json!(300);
    let input = scenario(
        "exec_clamp",
        "javascript",
        json!([{"kind": "execute", "source": source}]),
        json!({}),
        json!({}),
        limits,
    );
    let started = Instant::now();
    let result = run_ok(&input);
    let elapsed = started.elapsed();
    assert_eq!(result["status"], "timeout");
    assert_eq!(step(&result, 0)["status"], "timeout");
    assert_eq!(step(&result, 0)["timed_out"], true);
    assert_eq!(step(&result, 0)["killed"], true);
    assert!(elapsed < Duration::from_millis(2500), "elapsed {elapsed:?}");
    assert_eq!(step(&result, 0)["stdout"], "");
    assert_eq!(step(&result, 0)["console"], json!([]));
    assert_eq!(responses(&result, 0).len(), 1);
    assert_eq!(responses(&result, 0)[0]["verb"], "exec");
    assert_eq!(responses(&result, 0)[0]["payload"]["timed_out"], true);
    let receipts = step(&result, 0)["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["timed_out"], true);
    assert_receipt_valid(&receipts[0]);
    assert_no_marker(&marker);
}

#[test]
fn shutdown_kernel_timeout_no_orphans_and_normal_shutdown() {
    let _guard = lock();
    let before = runner_process_count();
    for (id, language, source, marker) in [
        (
            "shutdown_js",
            "javascript",
            format!(
                "const r=await k.exec([\"sh\",\"-c\",\"sleep 30; : gkh-shutdown-{}-js\"], {{timeout: 1}}); console.log(r.payload.timed_out, r.payload.returncode);",
                std::process::id()
            ),
            format!("gkh-shutdown-{}-js", std::process::id()),
        ),
        (
            "shutdown_py",
            "python",
            format!(
                "r=k.exec([\"sh\",\"-c\",\"sleep 30; : gkh-shutdown-{}-py\"], timeout=1); print(r.payload.timed_out, r.payload.returncode)",
                std::process::id()
            ),
            format!("gkh-shutdown-{}-py", std::process::id()),
        ),
    ] {
        let input = js_or_py_scenario(id, language, &source);
        let started = Instant::now();
        let result = run_ok(&input);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(result["status"], "ok", "{id}: {result}");
        assert_eq!(step(&result, 0)["status"], "ok");
        assert_eq!(responses(&result, 0)[0]["payload"]["timed_out"], true);
        let receipts = step(&result, 0)["receipts"].as_array().unwrap();
        assert_eq!(receipts.len(), 1);
        assert_receipt_valid(&receipts[0]);
        assert_no_marker(&marker);
    }
    assert_eq!(
        runner_process_count(),
        before,
        "runner process leaked after shutdown"
    );
}

fn js_or_py_scenario(id: &str, language: &str, source: &str) -> Value {
    scenario(
        id,
        language,
        json!([{"kind": "execute", "source": source}]),
        json!({}),
        json!({}),
        default_limits(),
    )
}

// ---------------------------------------------------------------------------
// Node permission-model probe, receipts, session env isolation
// ---------------------------------------------------------------------------

#[test]
fn node_permission_model_denies_fs_child_worker_probe() {
    let _guard = lock();
    let workspace = tempfile::tempdir().unwrap();
    let read_target = workspace.path().join("a.txt");
    let write_target = workspace.path().join("x.txt");
    fs::write(&read_target, "secret\n").unwrap();
    let probe = r#"
const fs = require('node:fs');
const cp = require('node:child_process');
const wt = require('node:worker_threads');
const mode = process.argv[1];
if (mode === 'read') { fs.readFileSync(process.argv[2], 'utf8'); console.log('READ_OK'); }
if (mode === 'write') { fs.writeFileSync(process.argv[2], 'x'); console.log('WRITE_OK'); }
if (mode === 'child') { cp.execSync('true'); console.log('CHILD_OK'); }
if (mode === 'worker') { new wt.Worker('0', {eval: true}); console.log('WORKER_OK'); }
"#;
    for mode in ["read", "write", "child", "worker"] {
        let output = Command::new(node_path())
            .arg("--permission")
            .arg(format!("--allow-fs-read={}", runtimes_dir().display()))
            .arg("-e")
            .arg(probe)
            .arg(mode)
            .arg(&read_target)
            .arg(&write_target)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "permission probe {mode} unexpectedly succeeded"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("ERR_ACCESS_DENIED")
                || stderr.contains("ERR_INVALID_PERMISSION")
                || stderr.to_lowercase().contains("permission"),
            "probe {mode} stderr: {stderr}"
        );
    }
    assert!(
        !write_target.exists(),
        "permission probe wrote a workspace file"
    );
}

#[test]
fn receipt_dedup_and_seals_and_session_env_isolation() {
    let _guard = lock();
    let input = js_scenario(
        "receipts",
        r#"
const a = await k.exec(["sh", "-c", "printf one"]);
const b = await k.exec(["sh", "-c", "printf two"]);
console.log(a.payload.returncode, b.payload.returncode, a.payload.stdout, b.payload.stdout);
"#,
    );
    let result = run_ok(&input);
    assert_eq!(step(&result, 0)["status"], "ok");
    assert_eq!(responses(&result, 0).len(), 2);
    let receipts = step(&result, 0)["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 2);
    assert_ne!(receipts[0]["sha256"], receipts[1]["sha256"]);
    assert_eq!(receipts[0]["argv"], json!(["sh", "-c", "printf one"]));
    assert_eq!(receipts[1]["argv"], json!(["sh", "-c", "printf two"]));
    for receipt in receipts {
        assert_receipt_valid(receipt);
        assert!(receipt["cwd"].as_str().unwrap().ends_with("/ws"));
        assert_eq!(receipt["prev_sha256"], "");
    }
    assert_eq!(result["totals"]["receipt_count"], 2);
    assert_eq!(result["totals"]["k_calls"], 2);

    // session.env is merged into the Phase 2 kernel env only; HOME/TMPDIR are
    // isolated under the scenario temp root and the runner never sees them.
    let mut input = js_scenario(
        "session_env",
        r#"
const r = await k.exec(["sh", "-c", "printf '%s|%s|%s|%s' \"$GKH_TEST_ENV\" \"$GKH_SESSION_ID\" \"$HOME\" \"$TMPDIR\""]);
console.log(r.payload.stdout);
"#,
    );
    input["session"]["env"] = json!({"GKH_TEST_ENV": "value"});
    let result = run_ok(&input);
    let stdout = step(&result, 0)["stdout"].as_str().unwrap();
    let (temp_root, workspace) = roots_from_result(&result);
    assert_eq!(
        stdout.trim_end(),
        format!("value|s1|{temp_root}/home|{temp_root}/tmp")
    );
    assert!(workspace.ends_with("/ws"));
    assert!(!stdout.contains(&std::env::var("HOME").unwrap_or_default()));
    assert!(step(&result, 0)["killed"].as_bool() == Some(false));
}
