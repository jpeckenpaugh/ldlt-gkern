mod common;

use common::*;
use gkh_adapter_host::canonical_json_string;
use serde_json::{json, Value};
use std::fs;

fn setup_sidecar(
    td: &tempfile::TempDir,
    script: &str,
    extra_args: &[&str],
    exec: &[&str],
) -> (String, String) {
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc = write_sidecar_descriptor(dir, script, extra_args);
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, exec));
    (
        desc.to_string_lossy().to_string(),
        policy_path.to_string_lossy().to_string(),
    )
}

#[test]
fn cli_version_exact() {
    let out = run_cli(&["--version"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n"
    );
    assert!(out.stderr.is_empty());
}

#[test]
fn cli_input_errors_exit_2_no_stdout() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy) = setup_sidecar(&td, "echo.py", &[], &["printf"]);
    let ws = td.path().join("ws");
    let args_json = ws.to_string_lossy().to_string();
    let cases: Vec<Vec<String>> = vec![
        vec![],
        vec!["bogus".into()],
        vec!["discover".into(), "--adapter".into(), desc.clone()],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "[1,2]".into(),
        ],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{".into(),
        ],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
            "--budget".into(),
            "0".into(),
        ],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
            "--budget".into(),
            "1000001".into(),
        ],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            "/no/such/policy.json".into(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
        ],
        vec![
            "invoke".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
            "--unknown".into(),
            "x".into(),
        ],
        vec![
            "bench".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
            "--iterations".into(),
            "0".into(),
        ],
        vec![
            "bench".into(),
            "--adapter".into(),
            desc.clone(),
            "--policy".into(),
            policy.clone(),
            "--verb".into(),
            "git_status".into(),
            "--args".into(),
            "{}".into(),
            "--iterations".into(),
            "10001".into(),
        ],
    ];
    for args in cases {
        let strs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let out = run_cli(&strs);
        assert_eq!(out.status.code(), Some(2), "args={:?}", args);
        assert!(out.stdout.is_empty(), "stdout must be empty for {:?}", args);
        assert!(!out.stderr.is_empty(), "stderr must be non-empty for {:?}", args);
    }
    let _ = args_json;
}

#[test]
fn cli_discover_and_task_filter() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy) = setup_sidecar(&td, "echo.py", &[], &["printf"]);
    let out = run_cli(&["discover", "--adapter", &desc, "--policy", &policy]);
    assert_eq!(out.status.code(), Some(0));
    let catalog = parse_stdout_json(&out);
    assert_eq!(catalog["filtered"], false);
    assert_eq!(catalog["adapter_id"], "test-sidecar");
    assert_eq!(catalog["verbs"].as_array().unwrap().len(), 1);
    let verb = catalog["verbs"][0].as_object().unwrap();
    let mut keys: Vec<&String> = verb.keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec!["input_schema", "keywords", "name", "required_permissions", "summary"]
    );
    let mut without = catalog.clone();
    without.as_object_mut().unwrap().remove("token_estimate");
    assert_eq!(
        catalog["token_estimate"],
        gkh_adapter_host::estimate(&without)
    );
    let canon = canonical_json_string(&catalog);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\n", canon)
    );

    for task in ["show git status", "repository", "zzzqqq", "ab"] {
        let out = run_cli(&[
            "discover",
            "--adapter",
            &desc,
            "--policy",
            &policy,
            "--task",
            task,
        ]);
        assert_eq!(out.status.code(), Some(0), "task={}", task);
        let cat = parse_stdout_json(&out);
        assert_eq!(cat["filtered"], true, "task={}", task);
        assert_eq!(cat["verbs"].as_array().unwrap().len(), 1, "task={}", task);
    }
    let out = run_cli(&[
        "discover",
        "--adapter",
        &desc,
        "--policy",
        &policy,
        "--task",
        "repository",
    ]);
    let cat = parse_stdout_json(&out);
    assert_eq!(cat["verbs"][0]["name"], "git_status");
}

#[test]
fn cli_invoke_success_default_budget_and_error_envelope() {
    let td = tempfile::tempdir().unwrap();
    let (desc, policy) = setup_sidecar(&td, "echo.py", &[], &["printf"]);
    let out = run_cli(&[
        "invoke",
        "--adapter",
        &desc,
        "--policy",
        &policy,
        "--verb",
        "git_status",
        "--args",
        "{}",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let env = parse_stdout_json(&out);
    assert_eq!(env["ok"], true);
    assert_eq!(env["budget"], 400);
    assert_eq!(env["payload"]["status"], "hello");
    assert!(env["provenance"]["commands"].as_array().unwrap().len() == 1);
    assert_eq!(env["verb"], "git_status");

    // Unknown verb -> error envelope, exit 0.
    let out = run_cli(&[
        "invoke",
        "--adapter",
        &desc,
        "--policy",
        &policy,
        "--verb",
        "git_diff",
        "--args",
        "{}",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let env = parse_stdout_json(&out);
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "UNKNOWN_VERB");
    assert_eq!(env["verb"], "git_diff");
    assert_eq!(env["token_estimate"], 0);
}

#[test]
fn cli_wasm_missing_module_and_discover_overreach() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc_path = write_wasm_descriptor(dir, "missing.wasm", "test-wasm");
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, &["git"]));
    let out = run_cli(&[
        "invoke",
        "--adapter",
        desc_path.to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
        "--verb",
        "git_status",
        "--args",
        "{}",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let env = parse_stdout_json(&out);
    assert_eq!(env["error"]["code"], "UNAVAILABLE");
    assert_eq!(env["verb"], "git_status");

    let out = run_cli(&[
        "discover",
        "--adapter",
        desc_path.to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let env = parse_stdout_json(&out);
    assert_eq!(env["error"]["code"], "UNAVAILABLE");
    assert_eq!(env["verb"], Value::Null);
    assert_eq!(env["budget"], 400);
}

#[test]
fn cli_bench_shape_persistence_and_stats() {
    let td = tempfile::tempdir().unwrap();
    let log = td.path().join("events.log");
    let log_arg = log.to_string_lossy().to_string();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc = write_sidecar_descriptor(dir, "bench_count.py", &[&log_arg]);
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, &["printf"]));
    let out = run_cli(&[
        "bench",
        "--adapter",
        desc.to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
        "--verb",
        "git_status",
        "--args",
        "{}",
        "--iterations",
        "5",
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let bench = parse_stdout_json(&out);
    assert_eq!(bench["protocol_version"], "gkh-adapter/1.0");
    assert_eq!(bench["adapter_id"], "test-sidecar");
    assert_eq!(bench["verb"], "git_status");
    assert_eq!(bench["iterations"], 5);
    let times = bench["invoke_ms"].as_array().unwrap();
    assert_eq!(times.len(), 5);
    assert_eq!(bench["runs"].as_array().unwrap().len(), 5);
    for t in times {
        assert!(t.as_f64().unwrap() >= 0.0);
    }
    for run in bench["runs"].as_array().unwrap() {
        assert_eq!(run["ok"], true);
        assert_eq!(run["truncated"], false);
        assert_eq!(run["error_code"], Value::Null);
    }
    assert_eq!(bench["ok_count"], 5);
    assert_eq!(bench["error_count"], 0);
    assert!(bench["manifest_ms"].as_f64().unwrap() > 0.0);
    assert!(bench["init_ms"].as_f64().unwrap() >= 0.0);
    assert!(bench["shutdown_ms"].as_f64().unwrap() >= 0.0);
    let vals: Vec<f64> = times.iter().map(|x| x.as_f64().unwrap()).collect();
    let sum: f64 = vals.iter().sum();
    let min = vals.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mean = sum / vals.len() as f64;
    let mut sorted = vals.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = sorted[sorted.len() / 2];
    let p95 = sorted[sorted.len() - 1];
    let summary = &bench["summary"];
    assert!((summary["min_ms"].as_f64().unwrap() - min).abs() <= 0.01);
    assert!((summary["max_ms"].as_f64().unwrap() - max).abs() <= 0.01);
    assert!((summary["mean_ms"].as_f64().unwrap() - mean).abs() <= 0.01);
    assert!((summary["median_ms"].as_f64().unwrap() - median).abs() <= 0.01);
    assert!((summary["p95_ms"].as_f64().unwrap() - p95).abs() <= 0.01);
    assert!((summary["total_ms"].as_f64().unwrap() - sum).abs() <= 0.01);

    // Persistent reuse: exactly one process spawn, one manifest, one initialize, 5 invokes.
    let log_text = fs::read_to_string(&log).unwrap();
    let events: Vec<&str> = log_text.lines().collect();
    assert_eq!(events.iter().filter(|e| **e == "start").count(), 1, "events={:?}", events);
    assert_eq!(events.iter().filter(|e| **e == "manifest").count(), 1, "events={:?}", events);
    assert_eq!(events.iter().filter(|e| **e == "initialize").count(), 1, "events={:?}", events);
    assert_eq!(events.iter().filter(|e| **e == "invoke").count(), 5, "events={:?}", events);
    assert_eq!(events.iter().filter(|e| **e == "shutdown").count(), 1, "events={:?}", events);
}

#[test]
fn cli_bench_wasm_persistent_instance() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc = write_wasm_descriptor(dir, "basic.wasm", "test-wasm");
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, &["git"]));
    let out = run_cli(&[
        "bench",
        "--adapter",
        desc.to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
        "--verb",
        "git_status",
        "--args",
        "{}",
        "--iterations",
        "3",
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let bench = parse_stdout_json(&out);
    assert_eq!(bench["iterations"], 3);
    assert_eq!(bench["invoke_ms"].as_array().unwrap().len(), 3);
    assert_eq!(bench["runs"].as_array().unwrap().len(), 3);
    assert_eq!(bench["ok_count"], 3);
    assert_eq!(bench["error_count"], 0);
    assert_eq!(bench["adapter_id"], "test-wasm");
    assert!(bench["manifest_ms"].as_f64().unwrap() > 0.0);
}

#[test]
fn cli_bench_handshake_failure_shape() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    let desc = write_sidecar_descriptor(dir, "bad_id.py", &[]);
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, &["printf"]));
    let out = run_cli(&[
        "bench",
        "--adapter",
        desc.to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
        "--verb",
        "git_status",
        "--args",
        "{}",
        "--iterations",
        "3",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let bench = parse_stdout_json(&out);
    assert_eq!(bench["iterations"], 0);
    assert_eq!(bench["invoke_ms"], json!([]));
    assert_eq!(bench["error"]["code"], "PROTOCOL_ERROR");
    assert_eq!(bench["adapter_id"], "test-sidecar");
    assert_eq!(bench["verb"], "git_status");
    assert!(bench["manifest_ms"].as_f64().unwrap() >= 0.0);
    assert!(bench["init_ms"].as_f64().unwrap() >= 0.0);
}

#[test]
fn cli_budget_truncation_envelope_dual_note() {
    let td = tempfile::tempdir().unwrap();
    let dir = td.path();
    let ws = create_ws(dir, "ws");
    copy_sidecar_script(dir, "_common.py");
    // Create a fixture that returns a long status string.
    let script = dir.join("epoch.py");
    fs::write(
        &script,
        r#"from _common import *
for msg in iter(read_msg, None):
    if not msg or "method" not in msg: continue
    m=msg["method"]; mid=msg.get("id"); p=msg.get("params") or {}
    if m=="manifest": respond(mid, MANIFEST)
    elif m=="initialize": respond(mid,{"ok":True,"protocol_version":"gkh-adapter/1.0","adapter_id":"test-sidecar"})
    elif m=="invoke":
        path=p.get("args",{}).get("path",".")
        respond(mid,{"payload":{"available":True,"path":path,"status":"X"*400}})
    elif m=="shutdown": respond(mid,{"ok":True}); break
"#,
    )
    .unwrap();
    let desc = json!({
        "id": "test-sidecar",
        "kind": "sidecar",
        "command": ["python3", "epoch.py"],
        "source_paths": ["epoch.py"]
    });
    fs::write(dir.join("descriptor.json"), serde_json::to_vec(&desc).unwrap()).unwrap();
    let policy_path = dir.join("policy.json");
    write_policy(&policy_path, &policy_value(&ws, &["printf"]));
    let out = run_cli(&[
        "invoke",
        "--adapter",
        dir.join("descriptor.json").to_str().unwrap(),
        "--policy",
        policy_path.to_str().unwrap(),
        "--verb",
        "git_status",
        "--args",
        "{}",
        "--budget",
        "30",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let env = parse_stdout_json(&out);
    assert_eq!(env["truncated"], true);
    let note = "payload exceeded budget=30 tokens (canonical compact JSON UTF-8 bytes // 4 \u{2014} heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest.";
    assert_eq!(env["payload"]["truncation_note"], note);
    assert_eq!(env["truncation_note"], note);
    assert_eq!(env["payload"]["truncated"], true);
    assert_eq!(env["token_estimate"], gkh_adapter_host::estimate(&env["payload"]));
    let status = env["payload"]["status"].as_str().unwrap();
    assert!(!status.is_empty() && status.chars().all(|c| c == 'X'));
    assert!(status.len() <= 400);
}
