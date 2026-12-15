use gkh_core_rs::json::{
    canonical, default_json, format_utc_isoformat, pretty_json, py_truthy, python_repr, python_str,
    sha256_hex,
};
use gkh_core_rs::receipts::{parse_tool_json, CommandReceipt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Instant;
use tempfile::TempDir;

fn c01_receipt() -> CommandReceipt {
    let mut receipt = CommandReceipt::new(
        vec![
            "probe".to_string(),
            "--flag".to_string(),
            "é—😀".to_string(),
        ],
        "/fixture/cwd".to_string(),
        3,
        "ok\nline\t\"q\" \\ end".to_string(),
        "err 😀".to_string(),
        "2026-01-01T00:00:00+00:00".to_string(),
        7,
    );
    receipt.stdin = "in\nput".to_string();
    receipt
}

#[test]
fn json_encoders_match_python_fixtures() {
    let ordered: Value = serde_json::from_str(r#"{"b":1,"a":2}"#).unwrap();
    assert_eq!(canonical(&ordered), r#"{"a":2,"b":1}"#);
    assert_eq!(default_json(&ordered), r#"{"b": 1, "a": 2}"#);
    assert_eq!(pretty_json(&ordered), "{\n  \"b\": 1,\n  \"a\": 2\n}");

    let complex: Value = serde_json::from_str(
        r#"{"s":"é—😀 \n\t\"q\" \\ / \u0000\u001f\u007f","arr":[1,2,{"z":true}],"empty":{},"el":[]}"#,
    )
    .unwrap();
    assert_eq!(
        canonical(&complex),
        r#"{"arr":[1,2,{"z":true}],"el":[],"empty":{},"s":"\u00e9\u2014\ud83d\ude00 \n\t\"q\" \\ / \u0000\u001f\u007f"}"#
    );
    assert_eq!(
        default_json(&complex),
        r#"{"s": "\u00e9\u2014\ud83d\ude00 \n\t\"q\" \\ / \u0000\u001f\u007f", "arr": [1, 2, {"z": true}], "empty": {}, "el": []}"#
    );
    assert_eq!(
        pretty_json(&complex),
        "{\n  \"s\": \"\\u00e9\\u2014\\ud83d\\ude00 \\n\\t\\\"q\\\" \\\\ / \\u0000\\u001f\\u007f\",\n  \"arr\": [\n    1,\n    2,\n    {\n      \"z\": true\n    }\n  ],\n  \"empty\": {},\n  \"el\": []\n}"
    );

    let floats: Value = serde_json::from_str(
        r#"{"float":1.0,"int":1,"zero":0.0,"half":0.5,"quarter":0.25,"milli":0.001,"two":0.002}"#,
    )
    .unwrap();
    assert_eq!(
        canonical(&floats),
        r#"{"float":1.0,"half":0.5,"int":1,"milli":0.001,"quarter":0.25,"two":0.002,"zero":0.0}"#
    );
    assert_eq!(
        default_json(&floats),
        r#"{"float": 1.0, "int": 1, "zero": 0.0, "half": 0.5, "quarter": 0.25, "milli": 0.001, "two": 0.002}"#
    );
    assert_eq!(
        pretty_json(&floats),
        "{\n  \"float\": 1.0,\n  \"int\": 1,\n  \"zero\": 0.0,\n  \"half\": 0.5,\n  \"quarter\": 0.25,\n  \"milli\": 0.001,\n  \"two\": 0.002\n}"
    );

    // Literal key order is preserved from insertion order (preserve_order).
    let mut preserved = serde_json::Map::new();
    preserved.insert("z".to_string(), json!(1));
    preserved.insert("a".to_string(), json!(2));
    assert_eq!(
        default_json(&Value::Object(preserved)),
        r#"{"z": 1, "a": 2}"#
    );
}

#[test]
fn python_helpers_repr_str_truthiness_sha() {
    assert_eq!(python_repr("gkh-no-such"), "'gkh-no-such'");
    assert_eq!(python_repr("a'b\\c\n"), "'a\\'b\\\\c\\n'");
    assert_eq!(python_repr("é—"), "'é—'");
    assert_eq!(python_str(&json!(null)), "None");
    assert_eq!(python_str(&json!(true)), "True");
    assert_eq!(python_str(&json!(false)), "False");
    assert_eq!(python_str(&json!(7)), "7");
    assert_eq!(python_str(&json!(1.0)), "1.0");
    assert_eq!(python_str(&json!("raw")), "raw");
    for falsey in [
        json!(null),
        json!(false),
        json!(0),
        json!(0.0),
        json!(""),
        json!([]),
        json!({}),
    ] {
        assert!(!py_truthy(&falsey), "expected falsey: {falsey}");
    }
    for truthy in [
        json!(true),
        json!(1),
        json!(0.5),
        json!("x"),
        json!([1]),
        json!({"a": 1}),
    ] {
        assert!(py_truthy(&truthy), "expected truthy: {truthy}");
    }
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(format_utc_isoformat(0, 0), "1970-01-01T00:00:00+00:00");
    assert_eq!(
        format_utc_isoformat(0, 123_456),
        "1970-01-01T00:00:00.123456+00:00"
    );
    assert_eq!(
        format_utc_isoformat(1_704_164_645, 0),
        "2024-01-02T03:04:05+00:00"
    );
}

#[test]
fn receipt_seal_vectors_and_key_order() {
    let receipt = c01_receipt();
    let unsealed = receipt.to_dict();
    let keys: Vec<&str> = unsealed.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "argv",
            "cwd",
            "returncode",
            "stdout",
            "stderr",
            "started_at",
            "duration_ms",
            "timed_out",
            "stdin",
            "sha256",
            "prev_sha256"
        ]
    );
    assert_eq!(unsealed["argv"], json!(["probe", "--flag", "é—😀"]));
    assert_eq!(unsealed["duration_ms"], json!(7));
    assert_eq!(unsealed["timed_out"], json!(false));
    assert_eq!(unsealed["stdin"], json!("in\nput"));
    assert_eq!(unsealed["sha256"], json!(""));
    assert_eq!(unsealed["prev_sha256"], json!(""));
    assert!(!receipt.is_seal_valid());

    let sealed = receipt.seal("");
    assert_eq!(
        sealed.sha256,
        "42dfc5062418759ccc243ac892da262cb7a8bacf0bf88381429dc9ebc5f52c9f"
    );
    assert_eq!(sealed.prev_sha256, "");
    assert!(sealed.is_seal_valid());

    let sealed_prev = receipt.seal(&"a".repeat(64));
    assert_eq!(
        sealed_prev.sha256,
        "f3c9d7cdc24d5bc0ffc20553b59c5d78cb27426c4cdab605279578a2f1d203e1"
    );
    assert_eq!(sealed_prev.prev_sha256, "a".repeat(64));
    assert!(sealed_prev.is_seal_valid());
    assert_ne!(sealed.sha256, sealed_prev.sha256);
    assert_eq!(receipt.seal(""), sealed);

    let mut preset = receipt.clone();
    preset.sha256 = "deadbeef".to_string();
    assert_eq!(preset.to_dict()["sha256"], json!("deadbeef"));
    let resealed = preset.seal("");
    assert_eq!(resealed.sha256, sealed.sha256);
    assert_eq!(resealed.prev_sha256, "");

    assert_eq!(
        sealed.to_dict()["sha256"],
        json!("42dfc5062418759ccc243ac892da262cb7a8bacf0bf88381429dc9ebc5f52c9f")
    );
    // Preset seal changes the body and therefore the hash.
    let mut bad_body = receipt.clone();
    bad_body.sha256 = sealed.sha256.clone();
    assert!(bad_body.is_seal_valid());
    bad_body.stdout.push('x');
    assert!(!bad_body.is_seal_valid());
}

#[test]
fn run_command_success_and_nonzero() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().to_string_lossy().into_owned();
    let argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "printf 'hello\\n'; printf 'oops\\n' >&2".to_string(),
    ];
    let receipt = gkh_core_rs::receipts::run_command(&argv, &cwd, 10, None, None).unwrap();
    assert_eq!(receipt.argv, argv);
    assert_eq!(receipt.cwd, cwd);
    assert_eq!(receipt.returncode, 0);
    assert_eq!(receipt.stdout, "hello\n");
    assert_eq!(receipt.stderr, "oops\n");
    assert_eq!(receipt.stdin, "");
    assert!(!receipt.timed_out);
    assert!(!receipt.sha256.is_empty());
    assert!(receipt.is_seal_valid());
    assert!(receipt.started_at.ends_with("+00:00"));
    assert!(!receipt.started_at.ends_with('Z'));

    let exit_argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "printf out; printf err >&2; exit 7".to_string(),
    ];
    let receipt = gkh_core_rs::receipts::run_command(&exit_argv, &cwd, 10, None, None).unwrap();
    assert_eq!(receipt.returncode, 7);
    assert_eq!(receipt.stdout, "out");
    assert_eq!(receipt.stderr, "err");
    assert!(!receipt.timed_out);
    assert!(receipt.is_seal_valid());
}

#[test]
fn run_command_stdin_and_env_replacement() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().to_string_lossy().into_owned();
    let argv = vec!["cat".to_string()];
    let receipt =
        gkh_core_rs::receipts::run_command(&argv, &cwd, 10, None, Some("line1\nline2\n")).unwrap();
    assert_eq!(receipt.stdout, "line1\nline2\n");
    assert_eq!(receipt.stdin, "line1\nline2\n");
    assert_eq!(receipt.returncode, 0);
    assert!(receipt.is_seal_valid());

    let mut env = HashMap::new();
    env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    env.insert("MY_VAR".to_string(), "v1".to_string());
    let env_argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "printf %s \"$MY_VAR\"".to_string(),
    ];
    let receipt =
        gkh_core_rs::receipts::run_command(&env_argv, &cwd, 10, Some(&env), None).unwrap();
    assert_eq!(receipt.stdout, "v1");
    assert_eq!(receipt.returncode, 0);
    assert!(receipt.is_seal_valid());
}

#[test]
fn run_command_missing_executable_and_cwd() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().to_string_lossy().into_owned();
    let argv = vec!["gkh-definitely-not-a-real-cli".to_string()];
    let err = gkh_core_rs::receipts::run_command(&argv, &cwd, 10, None, None).unwrap_err();
    assert_eq!(err.error_type_name(), "KernelError");
    assert_eq!(
        err.message(),
        "required CLI not found on PATH: 'gkh-definitely-not-a-real-cli' ([Errno 2] No such file or directory: 'gkh-definitely-not-a-real-cli'). The kernel orchestrates real local CLIs; install it or fix PATH."
    );

    let syntax_argv = vec!["echo hi | cat".to_string()];
    let err = gkh_core_rs::receipts::run_command(&syntax_argv, &cwd, 10, None, None).unwrap_err();
    assert_eq!(
        err.message(),
        "required CLI not found on PATH: 'echo hi | cat' ([Errno 2] No such file or directory: 'echo hi | cat'). The kernel orchestrates real local CLIs; install it or fix PATH. The command contains shell syntax (pipes/redirects/quotes) — k.exec does NOT run a shell. Either pass an argv array (['find', path, '-name', pattern]) or wrap in ['sh', '-c', 'your shell line']."
    );

    let missing_cwd = tmp.path().join("no-such-dir");
    let missing_cwd_str = missing_cwd.to_string_lossy().into_owned();
    let sh_argv = vec!["sh".to_string(), "-c".to_string(), "echo hi".to_string()];
    let err =
        gkh_core_rs::receipts::run_command(&sh_argv, &missing_cwd_str, 10, None, None).unwrap_err();
    assert_eq!(
        err.message(),
        format!(
            "required CLI not found on PATH: 'sh' ([Errno 2] No such file or directory: '{missing_cwd_str}'). The kernel orchestrates real local CLIs; install it or fix PATH."
        )
    );
}

#[test]
fn run_command_timeout_marker_and_process_group_kill() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().to_string_lossy().into_owned();
    let argv = vec!["sh".to_string(), "-c".to_string(), "sleep 5".to_string()];
    let started = Instant::now();
    let receipt = gkh_core_rs::receipts::run_command(&argv, &cwd, 1, None, None).unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed.as_millis() >= 900, "timeout too early: {elapsed:?}");
    assert!(elapsed.as_millis() < 4000, "timeout too late: {elapsed:?}");
    assert_eq!(receipt.returncode, -1);
    assert!(receipt.timed_out);
    assert_eq!(receipt.stdout, "");
    assert_eq!(
        receipt.stderr,
        "\n[grounded-kernel] TIMEOUT after 1s; output above is partial."
    );
    assert_eq!(receipt.stdin, "");
    assert!(receipt.is_seal_valid());
    assert!(receipt.duration_ms >= 900);

    // A background grandchild in the same process group must also die.
    let orphan_argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "sleep 30 & echo $! > child.pid; wait".to_string(),
    ];
    let receipt = gkh_core_rs::receipts::run_command(&orphan_argv, &cwd, 1, None, None).unwrap();
    assert!(receipt.timed_out);
    let pid_text = fs::read_to_string(tmp.path().join("child.pid")).unwrap();
    let pid = pid_text.trim();
    assert!(!pid.is_empty());
    let mut alive = true;
    for _ in 0..50 {
        let status = Command::new("sh")
            .arg("-c")
            .arg(format!("kill -0 {pid} 2>/dev/null"))
            .status()
            .unwrap();
        if !status.success() {
            alive = false;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive, "background child {pid} survived process-group kill");
}

#[test]
fn run_command_other_os_error_returns_unsealed_receipt() {
    let tmp = TempDir::new().unwrap();
    let script = tmp.path().join("not-executable");
    fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&script, perms).unwrap();
    let cwd = tmp.path().to_string_lossy().into_owned();
    let argv = vec![script.to_string_lossy().into_owned()];
    let receipt =
        gkh_core_rs::receipts::run_command(&argv, &cwd, 10, None, Some("recorded")).unwrap();
    assert_eq!(receipt.returncode, -1);
    assert_eq!(receipt.sha256, "");
    assert_eq!(receipt.prev_sha256, "");
    assert_eq!(receipt.stdout, "");
    assert!(receipt.stderr.starts_with("[grounded-kernel] OS ERROR: "));
    assert!(!receipt.timed_out);
    assert_eq!(receipt.stdin, "recorded");
    assert!(!receipt.is_seal_valid());
}

#[test]
fn parse_tool_json_scans_for_first_valid_value() {
    let value = parse_tool_json("Using SQLite backend: x\n{\"items\": [1, 2]}\n").unwrap();
    assert_eq!(value, json!({"items": [1, 2]}));

    let value = parse_tool_json("prefix [1, 2, 3] trailing junk").unwrap();
    assert_eq!(value, json!([1, 2, 3]));

    let value = parse_tool_json("nope {bad} then {\"a\": 1}").unwrap();
    assert_eq!(value, json!({"a": 1}));

    let value = parse_tool_json("{\"a\": \"}\"} trailing").unwrap();
    assert_eq!(value, json!({"a": "}"}));

    assert!(parse_tool_json("no json here").is_none());
    assert!(parse_tool_json("{unterminated").is_none());
}
