//! Scenario runner / CLI integration tests: fixture setup, env isolation,
//! deterministic git, operation dispatch, snapshots (workspace/sqlite/ledger/
//! home/temp/git), CLI exit codes and output formatting.

mod common;

use gkh_core_rs::receipts::spawn_command;
use gkh_core_rs::scenario::{result_to_text, run_scenario, validate_scenario};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn cli() -> &'static str {
    env!("CARGO_BIN_EXE_gkh-core-rs")
}

fn spawn_output(mut cmd: Command) -> Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    spawn_command(&mut cmd)
        .expect("spawn cli")
        .wait_with_output()
        .expect("run cli")
}

fn minimal_scenario() -> Value {
    json!({
        "schema_version": "gkh-scenario/1.0",
        "id": "scenario_test",
        "description": "integration scenario",
        "session": {},
        "fixture": {},
        "operations": [{"op": "verb_status", "id": "s1", "args": {"budget": 5000}}]
    })
}

#[test]
fn cli_version_exact() {
    let _test_lock = common::test_lock();
    let mut cmd = Command::new(cli());
    cmd.arg("--version");
    let out = spawn_output(cmd);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "gkh-core-rs 0.1.0 (gkh-phase2/1.0)\n"
    );
    assert!(out.stderr.is_empty());
}

#[test]
fn run_scenario_full_fixture_snapshots_and_cli_output() {
    let _test_lock = common::test_lock();
    let scenario = json!({
        "schema_version": "gkh-scenario/1.0",
        "id": "full_test",
        "description": "fixture + verbs + context + ledger + plugin",
        "session": {"workspace_name": "proj", "session_id": "custom-session", "atheneum_db_rel": "missing_atheneum.db"},
        "fixture": {
            "workspace_files": {
                "README.md": "# Demo\n",
                "src/app.py": "def add(a, b):\n    return a + b\n"
            },
            "workspace_binary_hex": {"data.bin": "00ff10"},
            "workspace_executables": {"run.sh": "#!/bin/sh\necho hi\n"},
            "workspace_dirs": ["empty_dir"],
            "symlinks": {"link.txt": "README.md"},
            "home_files": {".gkh/note.txt": "home-note\n"},
            "bin_files": {"my-stub": "#!/bin/sh\nprintf stub-ok\n"},
            "temp_files": {"outside/outside.txt": "outside\n"},
            "git": {
                "branch": "main",
                "commit_message": "initial fixture"
            }
        },
        "operations": [
            {"op": "verb_status", "id": "status", "args": {"budget": 5000}},
            {"op": "verb_read", "id": "read", "args": {"path": "README.md"}},
            {"op": "verb_write", "id": "write", "args": {"path": "notes.txt", "content": "note\n"}},
            {"op": "verb_exec", "id": "exec_env", "args": {"cmd": "printf %s \"$HOME\"; printf '|'; my-stub", "budget": 800}},
            {"op": "verb_search", "id": "search", "args": {"pattern": "MYSTUB_MISSING"}},
            {"op": "context_set_root_invariants", "id": "inv", "args": {"invariants": ["keep receipts"]}},
            {"op": "verb_open_thread", "id": "open", "args": {"thread_id": "t1", "title": "Thread One", "invariants": ["i1"]}},
            {"op": "context_add_node", "id": "node", "args": {"node_id": "n1", "kind": "receipt", "label": "check", "payload": {"exit_code": 0}}},
            {"op": "verb_compile_context", "id": "compile", "args": {"max_tokens": 4096, "budget": 2000}},
            {"op": "verb_close_thread", "id": "close", "args": {"thread_id": "t1", "summary": "done"}},
            {"op": "context_recall_thread", "id": "recall", "args": {"thread_id": "t1"}},
            {"op": "verb_inspect_node", "id": "inspect", "args": {"node_id": "n1"}},
            {"op": "ledger_append", "id": "append", "args": {
                "session_id": "s", "kind": "claim", "payload": {"msg": "hello"},
                "receipts": [{
                    "argv": ["probe"], "cwd": "/fixture/cwd", "returncode": 0,
                    "stdout": "ok", "stderr": "", "started_at": "2026-01-01T00:00:00+00:00",
                    "duration_ms": 0, "sha256": ""
                }]
            }},
            {"op": "ledger_verify", "id": "verify", "args": {"session_id": "s"}},
            {"op": "plugin_manifest", "id": "manifest", "args": {"plugin": "repomap"}},
            {"op": "plugin_invoke", "id": "git_status", "args": {"plugin": "gitops", "verb": "git_status", "args": {"path": "."}}},
            {"op": "receipt_seal", "id": "seal", "args": {
                "receipt": {
                    "argv": ["probe", "é"], "cwd": "/fixture/cwd", "returncode": 0,
                    "stdout": "ok", "stderr": "", "started_at": "2026-01-01T00:00:00+00:00",
                    "duration_ms": 3
                },
                "prev_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }},
            {"op": "ledger_hash_entry", "id": "hash", "args": {
                "entry": {"session_id": "x", "sequence": 0, "timestamp": "t", "kind": "k", "verdict": null, "payload": {}, "receipt_hashes": [], "prev_hash": "0", "entry_hash": "stale", "payload_full": {}, "receipts": []}
            }}
        ]
    });
    validate_scenario(&scenario).unwrap();
    let result = run_scenario(&scenario).unwrap();
    assert_eq!(result["schema_version"], Value::from("gkh-result/1.0"));
    assert_eq!(result["scenario_id"], Value::from("full_test"));
    let session = result["session"].as_object().unwrap();
    assert_eq!(session["workspace_name"], Value::from("proj"));
    assert_eq!(session["project"], Value::from("proj"));
    assert_eq!(session["session_id"], Value::from("custom-session"));
    let cwd = Path::new(session["cwd"].as_str().unwrap());
    assert!(cwd.is_absolute());
    assert_eq!(cwd.file_name().unwrap(), "proj");
    // Plugin status and git_head share the deterministic commit.
    let git_head = session["git_head"].as_str().unwrap().to_string();
    assert_eq!(git_head.len(), 40);
    assert!(git_head.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        result["snapshot"]["workspace_git_head"],
        Value::from(git_head.as_str())
    );
    assert_eq!(
        session["atheneum_db"].as_str().unwrap(),
        format!(
            "{}/missing_atheneum.db",
            cwd.parent().unwrap().to_string_lossy()
        )
    );

    let ops = result["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 18);
    assert_eq!(ops[0]["status"], Value::from("ok"));
    assert_eq!(ops[0]["response"]["verb"], Value::from("status"));
    assert_eq!(
        ops[0]["response"]["payload"]["project"],
        Value::from("proj")
    );
    assert_eq!(
        ops[0]["response"]["payload"]["git_head"],
        Value::from(git_head.as_str())
    );
    assert_eq!(ops[0]["response_ok"], Value::Bool(true));
    assert_eq!(
        ops[1]["response"]["payload"]["content"],
        Value::from("1: # Demo")
    );
    assert_eq!(ops[2]["response"]["payload"]["written"], Value::Bool(true));
    let exec_stdout = ops[3]["response"]["payload"]["stdout"].as_str().unwrap();
    let tmp_root = cwd.parent().unwrap();
    assert_eq!(
        exec_stdout,
        format!("{}|stub-ok", tmp_root.join("home").to_string_lossy())
    );
    assert_eq!(ops[4]["response"]["payload"]["found"], Value::Bool(false));
    assert_eq!(
        ops[4]["response"]["payload"]["guidance"],
        Value::from("no matches in the repo. If the question asks about this feature, the honest answer is UNKNOWN.")
    );
    assert_eq!(ops[5]["value"], Value::Null);
    assert_eq!(ops[6]["response"]["payload"]["status"], Value::from("OPEN"));
    assert_eq!(ops[7]["value"]["node_id"], Value::from("n1"));
    assert_eq!(
        ops[8]["response"]["payload"]["active_thread"],
        Value::from("t1")
    );
    assert_eq!(
        ops[9]["response"]["payload"]["status"],
        Value::from("ARCHIVED")
    );
    assert_eq!(
        ops[9]["response"]["payload"]["archived_to"],
        Value::from(
            tmp_root
                .join("proj/.gkh/archive.db")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(ops[10]["value"]["status"], Value::from("ARCHIVED"));
    assert_eq!(ops[10]["value"]["node_ids"], json!(["n1"]));
    assert_eq!(ops[11]["response"]["payload"]["node_id"], Value::from("n1"));
    assert_eq!(
        ops[12]["response"]["payload"]["available"],
        Value::Bool(false)
    );
    assert_eq!(
        ops[13]["response"]["payload"]["verdict"],
        Value::from("PASS")
    );
    assert_eq!(ops[13]["response"]["payload"]["entries"], Value::from(1));
    assert_eq!(ops[14]["value"]["name"], Value::from("repomap"));
    assert_eq!(ops[14]["value"]["loaded"], Value::Bool(true));
    assert_eq!(ops[15]["status"], Value::from("ok"));
    assert_eq!(
        ops[15]["response"]["verb"],
        Value::from("gitops.git_status")
    );
    assert_eq!(
        ops[15]["response"]["payload"]["available"],
        Value::Bool(true)
    );
    assert_eq!(
        ops[15]["response"]["payload"]["path"],
        Value::from(cwd.to_string_lossy().as_ref())
    );
    assert_eq!(ops[16]["value"]["hash_valid"], Value::Bool(true));
    assert_eq!(ops[16]["value"]["deterministic"], Value::Bool(true));
    assert_eq!(
        ops[16]["value"]["prev_chain_changes_hash"],
        Value::Bool(true)
    );
    let hash = ops[17]["value"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

    // Response results carry validity array and repr/str.
    let validity = ops[1]["receipt_hash_validity"].as_array().unwrap();
    assert_eq!(validity, &vec![Value::Null]);
    assert!(ops[1]["response_repr"]
        .as_str()
        .unwrap()
        .starts_with("<Response read: ~"));
    assert!(ops[1]["response_str"]
        .as_str()
        .unwrap()
        .starts_with("{\n  \"path\": \"README.md\""));

    // Snapshot workspace excludes .git/.gkh, records files/symlink hashes.
    let ws_files = result["snapshot"]["workspace_files"].as_object().unwrap();
    assert!(ws_files.contains_key("README.md"));
    assert!(ws_files.contains_key("data.bin"));
    assert_eq!(ws_files["data.bin"]["bytes"], Value::from(3));
    assert_eq!(ws_files["link.txt"], json!({"symlink":"README.md"}));
    assert!(ws_files.contains_key("notes.txt"));
    assert!(!ws_files.contains_key("empty_dir"));
    assert!(!ws_files
        .keys()
        .any(|k| k.starts_with(".git") || k.starts_with(".gkh")));
    assert_eq!(ws_files["run.sh"]["bytes"], Value::from(18));

    // SQLite archive logical dump.
    let archives = result["snapshot"]["sqlite_archives"].as_object().unwrap();
    let archive = &archives[".gkh/archive.db"];
    let tables = archive["tables"].as_array().unwrap();
    assert_eq!(tables.len(), 2);
    assert_eq!(tables[0]["name"], Value::from("threads_archive"));
    assert_eq!(
        tables[0]["columns"],
        json!([
            "thread_id",
            "session_id",
            "title",
            "status",
            "summary",
            "invariants",
            "node_ids",
            "created_at",
            "closed_at"
        ])
    );
    let thread_row = tables[0]["rows"][0].as_array().unwrap();
    assert_eq!(thread_row[0], Value::from("t1"));
    assert_eq!(thread_row[1], Value::from("custom-session"));
    assert_eq!(thread_row[3], Value::from("ARCHIVED"));
    assert_eq!(thread_row[6], Value::from("[\"n1\"]"));
    assert_eq!(tables[1]["name"], Value::from("thread_nodes_archive"));
    let node_row = tables[1]["rows"][0].as_array().unwrap();
    assert_eq!(node_row[0], Value::from("n1"));
    assert_eq!(node_row[4], Value::from("{\"exit_code\": 0}"));

    // Ledger artifacts parsed journal and receipt store.
    let ledger = result["snapshot"]["ledger_artifacts"].as_object().unwrap();
    let lines = ledger["s.jsonl"].as_array().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["sequence"], Value::from(0));
    assert_eq!(lines[0]["payload_full"], json!({"msg":"hello"}));
    assert_eq!(lines[0]["receipt_hashes"].as_array().unwrap().len(), 1);
    let receipt_key = ledger
        .keys()
        .find(|k| k.starts_with("receipts/"))
        .expect("receipt store file snapshotted");
    assert_eq!(ledger[receipt_key]["stdout"], Value::from("ok"));

    // Home files include fixture home file only; no host home leakage.
    let home_files = result["snapshot"]["home_files"].as_object().unwrap();
    assert!(home_files.contains_key(".gkh/note.txt"));
    assert_eq!(
        home_files[".gkh/note.txt"]["text"],
        Value::from("home-note\n")
    );
    // Temp files include outside fixture, not workspace/home/tmp/bin.
    let temp_files = result["snapshot"]["temp_files"].as_object().unwrap();
    assert!(temp_files.contains_key("outside/outside.txt"));
    assert!(!temp_files
        .keys()
        .any(|k| k.starts_with("proj/") || k.starts_with("home/")));

    // Raw result is ASCII and ends with newline in text form.
    let text = result_to_text(&result);
    assert!(text.ends_with('\n'));
    assert!(text.is_ascii());

    // Temp root cleaned up after run.
    assert!(!tmp_root.exists());

    // CLI writing to a file produces the same shape and exit 0.
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("scenario.json");
    let output = temp.path().join("out/result.json");
    fs::write(&input, serde_json::to_string(&scenario).unwrap()).unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"])
        .arg(&input)
        .arg("--output")
        .arg(&output);
    let out = spawn_output(cmd);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let cli_result: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
    assert_eq!(cli_result["scenario_id"], Value::from("full_test"));
    assert_eq!(cli_result["operations"].as_array().unwrap().len(), 18);
}

#[test]
fn cli_stdout_default_and_harness_errors_exit_two() {
    let _test_lock = common::test_lock();
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("s.json");
    fs::write(&input, serde_json::to_string(&minimal_scenario()).unwrap()).unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"]).arg(&input);
    let out = spawn_output(cmd);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["operations"][0]["id"], Value::from("s1"));
    assert_eq!(result["session"]["workspace_name"], Value::from("ws"));
    assert_eq!(result["session"]["session_id"], Value::from("ws-session"));
    assert_eq!(
        result["operations"][0]["response"]["verb"],
        Value::from("status")
    );

    // Unknown operation / extra property / malformed JSON / missing input -> exit 2.
    let mut bad = minimal_scenario();
    bad["operations"] = json!([{"op": "no_such_op"}]);
    let bad_path = temp.path().join("bad.json");
    fs::write(&bad_path, serde_json::to_string(&bad).unwrap()).unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"]).arg(&bad_path);
    let out = spawn_output(cmd);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("harness error"));
    assert!(out.stdout.is_empty());

    let mut extra = minimal_scenario();
    extra["unexpected"] = json!(true);
    fs::write(&bad_path, serde_json::to_string(&extra).unwrap()).unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"]).arg(&bad_path);
    let out = spawn_output(cmd);
    assert_eq!(out.status.code(), Some(2));

    fs::write(&bad_path, "{not json").unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"]).arg(&bad_path);
    let out = spawn_output(cmd);
    assert_eq!(out.status.code(), Some(2));

    let mut cmd = Command::new(cli());
    cmd.arg("run-scenario");
    let out = spawn_output(cmd);
    assert_eq!(out.status.code(), Some(2));
    let mut cmd = Command::new(cli());
    cmd.arg("--bogus");
    let out = spawn_output(cmd);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn scenario_git_fixture_is_deterministic_and_errors_are_per_op() {
    let _test_lock = common::test_lock();
    let scenario = json!({
        "schema_version": "gkh-scenario/1.0",
        "id": "git_deterministic",
        "description": "git fixture deterministic head and per-op error capture",
        "session": {},
        "fixture": {
            "workspace_files": {"README.md": "# demo\n"},
            "git": {"init": true}
        },
        "operations": [
            {"op": "verb_status", "id": "s", "args": {"budget": 5000}},
            {"op": "context_add_edge", "id": "bad", "args": {"from_node": "missing", "to_node": "x", "relation": "r"}},
            {"op": "verb_read", "id": "conflict", "args": {"path": "README.md", "start": 1, "start_line": 1}},
            {"op": "context_compile", "id": "compile"}
        ]
    });
    let first = run_scenario(&scenario).unwrap();
    let second = run_scenario(&scenario).unwrap();
    let head1 = first["session"]["git_head"].as_str().unwrap();
    let head2 = second["session"]["git_head"].as_str().unwrap();
    assert_eq!(head1, head2);
    assert_eq!(
        first["operations"][0]["response"]["payload"]["git_head"],
        Value::from(head1)
    );
    assert_eq!(first["snapshot"]["workspace_git_head"], Value::from(head1));
    let err = &first["operations"][1];
    assert_eq!(err["status"], Value::from("error"));
    assert_eq!(err["error_type"], Value::from("ValueError"));
    assert_eq!(
        err["error_message"],
        Value::from("Source node \"missing\" does not exist")
    );
    let conflict = &first["operations"][2];
    assert_eq!(conflict["error_type"], Value::from("TypeError"));
    assert_eq!(
        conflict["error_message"],
        Value::from("k.read() got both 'start' and 'start_line' \u{2014} pass only one")
    );
    assert_eq!(first["operations"][3]["status"], Value::from("ok"));

    // Fixture git init false skips repo creation.
    let mut no_init = scenario.clone();
    no_init["fixture"]["git"] = json!({"init": false});
    let no_git = run_scenario(&no_init).unwrap();
    assert_eq!(no_git["session"]["git_head"], Value::Null);
    assert!(no_git["snapshot"]["workspace_files"]
        .as_object()
        .unwrap()
        .keys()
        .all(|k| !k.starts_with(".git")));
}

#[test]
fn scenario_validation_rejects_bad_shapes() {
    let _test_lock = common::test_lock();
    let mut bad = minimal_scenario();
    bad["schema_version"] = json!("bad");
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["id"] = json!("BadId");
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["operations"] = json!([]);
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["operations"] = json!([{"op": "verb_read", "args": {"path": 1}}]);
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["operations"] =
        json!([{"op": "verb_write", "args": {"path": "x", "content": "y", "extra": true}}]);
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["session"] = json!({"workspace_name": "../bad"});
    assert!(validate_scenario(&bad).is_err());
    let mut bad = minimal_scenario();
    bad["fixture"]["workspace_binary_hex"] = json!({"x": "zz"});
    assert!(validate_scenario(&bad).is_err());
    let ok = minimal_scenario();
    assert!(validate_scenario(&ok).is_ok());
}

#[test]
fn scenario_timeout_operation_returns_error_result_not_harness_error() {
    let _test_lock = common::test_lock();
    let temp = tempfile::tempdir().unwrap();
    let scenario = json!({
        "schema_version": "gkh-scenario/1.0",
        "id": "timeout_test",
        "description": "exec timeout inside scenario",
        "session": {},
        "fixture": {},
        "operations": [
            {"op": "verb_exec", "id": "t", "args": {"cmd": ["sh", "-c", "sleep 5"], "timeout": 1}},
            {"op": "verb_status", "id": "after", "args": {"budget": 5000}}
        ]
    });
    let input = temp.path().join("s.json");
    fs::write(&input, serde_json::to_string(&scenario).unwrap()).unwrap();
    let mut cmd = Command::new(cli());
    cmd.args(["run-scenario", "--input"]).arg(&input);
    let out = spawn_output(cmd);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let first = &result["operations"][0];
    assert_eq!(first["status"], Value::from("ok"));
    assert_eq!(first["response"]["payload"]["returncode"], Value::from(-1));
    assert_eq!(first["response"]["payload"]["timed_out"], Value::Bool(true));
    assert_eq!(
        first["response"]["payload"]["stderr"],
        Value::from("\n[grounded-kernel] TIMEOUT after 1s; output above is partial.")
    );
    assert_eq!(result["operations"][1]["status"], Value::from("ok"));
}
