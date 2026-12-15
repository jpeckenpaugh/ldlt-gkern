use gkh_core_rs::json::{default_json, sha256_hex};
use gkh_core_rs::ledger::{
    compute_entry_hash, compute_entry_hash_value, hash_receipt, hash_receipt_value, ledger_append,
    ledger_verify, LocalLedgerHost,
};
use gkh_core_rs::receipts::CommandReceipt;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

fn host(tmp: &TempDir) -> LocalLedgerHost {
    LocalLedgerHost::new(
        tmp.path().to_path_buf(),
        tmp.path().join("missing_atheneum.db"),
    )
}

fn probe_value() -> Value {
    json!({
        "argv": ["probe"],
        "cwd": "/fixture/cwd",
        "returncode": 0,
        "stdout": "ok",
        "stderr": "",
        "started_at": "2026-01-01T00:00:00+00:00",
        "duration_ms": 0,
        "timed_out": false,
        "stdin": ""
    })
}

fn read_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn craft_entry(
    session_id: &str,
    sequence: i64,
    payload: Value,
    prev_hash: &str,
) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert(
        "session_id".to_string(),
        Value::String(session_id.to_string()),
    );
    entry.insert("sequence".to_string(), Value::from(sequence));
    entry.insert(
        "timestamp".to_string(),
        Value::String("2026-01-01T00:00:00+00:00".to_string()),
    );
    entry.insert("kind".to_string(), Value::String("claim".to_string()));
    entry.insert("verdict".to_string(), Value::Null);
    entry.insert("payload".to_string(), payload);
    entry.insert("receipt_hashes".to_string(), json!([]));
    entry.insert(
        "prev_hash".to_string(),
        Value::String(prev_hash.to_string()),
    );
    let hash = compute_entry_hash(&entry);
    entry.insert("entry_hash".to_string(), Value::String(hash));
    entry
}

fn write_journal(tmp: &TempDir, session_id: &str, lines: &[Map<String, Value>]) {
    let dir = tmp.path().join(".gkh").join("ledger");
    fs::create_dir_all(&dir).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&default_json(&Value::Object(line.clone())));
        text.push('\n');
    }
    fs::write(dir.join(format!("{session_id}.jsonl")), text).unwrap();
}

fn make_stub(tmp: &TempDir) -> (std::path::PathBuf, HashMap<String, String>) {
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("atheneum");
    fs::write(
        &stub,
        r#"#!/bin/sh
if [ "$1" = "memory-store" ]; then
  if [ "$STUB_MODE" = "store-fail" ]; then
    i=0
    while [ $i -lt 350 ]; do printf 'e'; i=$((i+1)); done >&2
    exit 3
  fi
  printf '{"ok": true}'
  exit 0
fi
if [ "$1" = "memory-get" ]; then
  case "$STUB_MODE" in
    empty-get) printf '{"items": []}'; exit 0 ;;
    fail-get) i=0; while [ $i -lt 350 ]; do printf 'e'; i=$((i+1)); done >&2; exit 2 ;;
    notfound-get) printf 'not found' >&2; exit 1 ;;
    get-chain) cat "$STUB_GET_FILE"; exit 0 ;;
    *) printf '{"items": []}'; exit 0 ;;
  esac
fi
exit 2
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&stub, perms).unwrap();
    let mut env = HashMap::new();
    env.insert(
        "PATH".to_string(),
        format!("{}:/usr/bin:/bin", bin.to_string_lossy()),
    );
    env.insert("STUB_MODE".to_string(), "empty-get".to_string());
    (stub, env)
}

#[test]
fn hash_vectors_and_exclusions() {
    let receipt_dict = json!({
        "argv": ["echo", "é"],
        "cwd": "/x",
        "returncode": 0,
        "stdout": "ok",
        "stderr": "",
        "started_at": "2026-01-01T00:00:00+00:00",
        "duration_ms": 3,
        "timed_out": false,
        "stdin": ""
    });
    assert_eq!(
        hash_receipt_value(&receipt_dict),
        "5e7bd4bb5cd303a7e89cec2f4dba6653e9ef295ac070fe0fbbf43e3b6c5428c1"
    );
    // Truthy supplied sha256 wins unchanged.
    assert_eq!(
        hash_receipt_value(&json!({"sha256": "abc123", "argv": ["x"]})),
        "abc123"
    );
    assert_eq!(
        hash_receipt_value(&json!({"sha256": 42, "argv": ["x"]})),
        "42"
    );
    // Falsey sha256 is not reused; the dict is hashed exactly as supplied.
    let no_sha = json!({"sha256": "", "argv": ["x"]});
    let without_sha = json!({"argv": ["x"]});
    assert_eq!(
        hash_receipt_value(&no_sha),
        sha256_hex(gkh_core_rs::json::canonical(&no_sha).as_bytes())
    );
    assert_eq!(
        hash_receipt_value(&without_sha),
        sha256_hex(gkh_core_rs::json::canonical(&without_sha).as_bytes())
    );
    assert_ne!(
        hash_receipt_value(&no_sha),
        hash_receipt_value(&without_sha)
    );

    let probe = CommandReceipt::new(
        vec!["probe".to_string()],
        "/fixture/cwd".to_string(),
        0,
        "ok".to_string(),
        String::new(),
        "2026-01-01T00:00:00+00:00".to_string(),
        0,
    );
    assert_eq!(
        hash_receipt(&probe),
        "3a862af10274d0b29a56a6b5d2f6ed9d0f701f42d1b16b1be72481d1f51615aa"
    );
    let sealed = probe.seal("");
    assert_eq!(hash_receipt(&sealed), sealed.sha256);
    assert_eq!(hash_receipt(&sealed), hash_receipt(&probe));

    let fixed_entry: Value = serde_json::from_str(
        r#"{"session_id":"s1","sequence":0,"timestamp":"2026-01-01T00:00:00+00:00","kind":"claim","verdict":null,"payload":{"msg":"hello"},"receipt_hashes":[],"prev_hash":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
    )
    .unwrap();
    let fixed_hash = compute_entry_hash_value(&fixed_entry).unwrap();
    assert_eq!(
        fixed_hash,
        "46cfb00188cda28f9dfe519bfedfe40c12eddf8c3bab43d76911ee8291b2b4fb"
    );
    let mut with_extras = fixed_entry.as_object().unwrap().clone();
    with_extras.insert("payload_full".to_string(), json!({"ignored": true}));
    with_extras.insert("receipts".to_string(), json!([1, 2]));
    assert_eq!(compute_entry_hash(&with_extras), fixed_hash);
    let mut with_hash = fixed_entry.as_object().unwrap().clone();
    with_hash.insert("entry_hash".to_string(), json!(fixed_hash));
    assert_eq!(compute_entry_hash(&with_hash), fixed_hash);

    let unicode_entry: Value = serde_json::from_str(
        r#"{"session_id":"s1","sequence":0,"timestamp":"2026-01-01T00:00:00+00:00","kind":"claim","verdict":null,"payload":{"msg":"é—😀"},"receipt_hashes":[],"prev_hash":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
    )
    .unwrap();
    assert_eq!(
        compute_entry_hash_value(&unicode_entry).unwrap(),
        "b2bcde2e8147855ae986e9e0e211cff9f0f916b7cadddff254c697f369bbc0eb"
    );
    assert!(compute_entry_hash_value(&json!(7)).is_err());
}

#[test]
fn append_absent_db_is_local_first_with_journal_and_receipt_store() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("missing_atheneum.db");
    assert!(!db.exists());
    let mut host = host(&tmp);
    let receipt_hash_expected = "268975b99ef6fc191b241cbd7287b7de07f480132ea43c42cc87c6f95e8cdd8e";
    assert_eq!(hash_receipt_value(&probe_value()), receipt_hash_expected);

    let response = ledger_append(
        &mut host,
        "conf_session",
        "claim",
        None,
        json!({"msg": "hello"}),
        &[probe_value()],
        400,
    )
    .unwrap();
    assert_eq!(response.verb, "ledger_append");
    assert_eq!(
        response.payload,
        json!({
            "available": false,
            "reason": format!(
                "no atheneum DB at {}; ledger is unavailable.",
                db.to_string_lossy()
            )
        })
    );
    assert!(response.ok());
    assert!(response.receipts().is_empty());

    let journal_path = tmp.path().join(".gkh/ledger/conf_session.jsonl");
    assert!(journal_path.exists());
    let lines = read_lines(&journal_path);
    assert_eq!(lines.len(), 1);
    let line = lines[0].as_object().unwrap();
    let keys: Vec<&str> = line.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "session_id",
            "sequence",
            "timestamp",
            "kind",
            "verdict",
            "payload",
            "receipt_hashes",
            "prev_hash",
            "entry_hash",
            "payload_full",
            "receipts"
        ]
    );
    assert_eq!(line["session_id"], json!("conf_session"));
    assert_eq!(line["sequence"], json!(0));
    assert_eq!(line["kind"], json!("claim"));
    assert_eq!(line["verdict"], Value::Null);
    assert_eq!(line["payload"], json!({"msg": "hello"}));
    assert_eq!(line["receipt_hashes"], json!([receipt_hash_expected]));
    assert_eq!(line["prev_hash"], json!("0".repeat(64)));
    assert_eq!(line["payload_full"], json!({"msg": "hello"}));
    assert_eq!(line["receipts"], json!([probe_value()]));
    let stored_hash = line["entry_hash"].as_str().unwrap();
    assert_eq!(stored_hash.len(), 64);
    assert_eq!(compute_entry_hash(line), stored_hash);

    let receipt_file = tmp
        .path()
        .join(".gkh/ledger/receipts")
        .join(format!("{receipt_hash_expected}.json"));
    assert!(receipt_file.exists());
    let receipt_text = fs::read_to_string(&receipt_file).unwrap();
    assert!(!receipt_text.ends_with('\n'));
    assert_eq!(receipt_text, default_json(&probe_value()));
    assert_eq!(
        serde_json::from_str::<Value>(&receipt_text).unwrap(),
        probe_value()
    );

    // Second append chains to the first entry; supplied sha256 wins for store.
    let response = ledger_append(
        &mut host,
        "conf_session",
        "verdict",
        Some("PASS"),
        json!({"msg": "second"}),
        &[json!({"sha256": "abc123", "extra": 1})],
        400,
    )
    .unwrap();
    assert!(response.ok());
    let lines = read_lines(&journal_path);
    assert_eq!(lines.len(), 2);
    let second = lines[1].as_object().unwrap();
    assert_eq!(second["sequence"], json!(1));
    assert_eq!(second["verdict"], json!("PASS"));
    assert_eq!(second["prev_hash"], json!(stored_hash));
    assert_eq!(second["receipt_hashes"], json!(["abc123"]));
    assert_eq!(
        second["entry_hash"].as_str().unwrap(),
        compute_entry_hash(second)
    );
    let second_hash = second["entry_hash"].as_str().unwrap();
    assert_eq!(compute_entry_hash(second), second_hash);

    let store_file = tmp.path().join(".gkh/ledger/receipts/abc123.json");
    assert!(store_file.exists());
    assert_eq!(
        fs::read_to_string(&store_file).unwrap(),
        r#"{"sha256": "abc123", "extra": 1}"#
    );
}

#[test]
fn digest_boundary_16000_vs_16001_and_chain_verify() {
    let tmp = TempDir::new().unwrap();
    let mut host = host(&tmp);
    let small_payload = json!({"data": "q".repeat(15988)});
    assert_eq!(default_json(&small_payload).chars().count(), 16000);
    let response = ledger_append(
        &mut host,
        "boundary",
        "claim",
        None,
        small_payload.clone(),
        &[],
        400,
    )
    .unwrap();
    assert!(response.ok());

    let big_payload = json!({"data": "q".repeat(15989)});
    assert_eq!(default_json(&big_payload).chars().count(), 16001);
    let response = ledger_append(
        &mut host,
        "boundary",
        "verdict",
        Some("PASS"),
        big_payload.clone(),
        &[],
        400,
    )
    .unwrap();
    assert!(response.ok());

    let journal_path = tmp.path().join(".gkh/ledger/boundary.jsonl");
    let lines = read_lines(&journal_path);
    assert_eq!(lines.len(), 2);
    let first = lines[0].as_object().unwrap();
    assert_eq!(first["payload"], small_payload);
    assert_eq!(first["payload_full"], small_payload);
    let first_hash = first["entry_hash"].as_str().unwrap().to_string();

    let second = lines[1].as_object().unwrap();
    assert_eq!(second["sequence"], json!(1));
    assert_eq!(second["prev_hash"], json!(first_hash));
    let digest = second["payload"].as_object().unwrap();
    let digest_keys: Vec<&str> = digest.keys().map(String::as_str).collect();
    assert_eq!(digest_keys, vec!["_digest", "_bytes", "_journal"]);
    assert_eq!(
        digest["_digest"],
        json!("28824dbc0dc4b98602fae05d2f430ae829e3043c65974d40d5957ca6b633250c")
    );
    assert_eq!(digest["_bytes"], json!(16001));
    assert_eq!(
        digest["_journal"],
        json!(journal_path.to_string_lossy().into_owned())
    );
    assert_eq!(second["payload_full"], big_payload);
    assert_eq!(
        digest["_digest"],
        json!(sha256_hex(default_json(&big_payload).as_bytes()))
    );
    assert_eq!(
        second["entry_hash"].as_str().unwrap(),
        compute_entry_hash(second)
    );

    let verify = ledger_verify(&mut host, "boundary", 400).unwrap();
    assert_eq!(
        verify.payload,
        json!({
            "available": true,
            "session_id": "boundary",
            "verdict": "PASS",
            "reason": "chain verified successfully",
            "entries": 2
        })
    );
    assert!(verify.ok());
    assert!(verify.receipts().is_empty());
    assert_eq!(
        verify.repr_string(),
        format!(
            "<Response ledger_verify: ~{} tok (budget 400), 0 receipts>",
            verify.token_estimate
        )
    );

    let unknown = ledger_verify(&mut host, "unknown_session", 400).unwrap();
    assert_eq!(
        unknown.payload,
        json!({
            "available": false,
            "reason": format!(
                "no atheneum DB at {}; ledger verify is unavailable.",
                tmp.path().join("missing_atheneum.db").to_string_lossy()
            )
        })
    );
    assert!(unknown.ok());
}

#[test]
fn tamper_corrupt_gap_linkage_and_hash_failures() {
    let tmp = TempDir::new().unwrap();
    let mut host = host(&tmp);

    // Tamper via real filesystem edit of the journal.
    ledger_append(
        &mut host,
        "tamper",
        "claim",
        None,
        json!({"msg": "tamper-me", "seq": 1}),
        &[],
        400,
    )
    .unwrap();
    ledger_append(
        &mut host,
        "tamper",
        "claim",
        None,
        json!({"msg": "second", "seq": 2}),
        &[],
        400,
    )
    .unwrap();
    let pass = ledger_verify(&mut host, "tamper", 400).unwrap();
    assert_eq!(pass.payload["verdict"], json!("PASS"));
    assert_eq!(pass.payload["entries"], json!(2));

    let journal_path = tmp.path().join(".gkh/ledger/tamper.jsonl");
    let text = fs::read_to_string(&journal_path).unwrap();
    let patched = text.replacen("\"msg\": \"second\"", "\"msg\": \"tampered\"", 1);
    assert_ne!(text, patched);
    fs::write(&journal_path, patched).unwrap();
    let tampered = ledger_verify(&mut host, "tamper", 400).unwrap();
    assert_eq!(
        tampered.payload,
        json!({
            "available": true,
            "session_id": "tamper",
            "verdict": "FAIL",
            "reason": "hash mismatch at index 1 (seq 1): tampered data"
        })
    );
    assert!(tampered.ok());
    assert!(tampered.receipts().is_empty());

    // Corrupt journal (invalid JSON).
    let ledger_dir = tmp.path().join(".gkh/ledger");
    let corrupt_path = ledger_dir.join("corrupt_session.jsonl");
    fs::write(&corrupt_path, "{not-json\n").unwrap();
    let corrupt = ledger_verify(&mut host, "corrupt_session", 400).unwrap();
    assert_eq!(corrupt.payload["available"], json!(true));
    assert_eq!(corrupt.payload["session_id"], json!("corrupt_session"));
    assert_eq!(corrupt.payload["verdict"], json!("FAIL"));
    let reason = corrupt.payload["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!(
            "local journal is corrupt: {}: ",
            corrupt_path.to_string_lossy()
        )),
        "unexpected reason: {reason}"
    );

    // Non-object JSON line is also a corrupt journal.
    fs::write(ledger_dir.join("listline.jsonl"), "[1,2]\n").unwrap();
    let corrupt = ledger_verify(&mut host, "listline", 400).unwrap();
    assert_eq!(corrupt.payload["verdict"], json!("FAIL"));
    assert!(corrupt.payload["reason"]
        .as_str()
        .unwrap()
        .starts_with("local journal is corrupt: "));

    // Sequence gap at index 1.
    let zero = "0".repeat(64);
    let entry0 = craft_entry("gap_session", 0, json!({"n": 0}), &zero);
    let entry1 = craft_entry("gap_session", 2, json!({"n": 2}), &zero);
    write_journal(&tmp, "gap_session", &[entry0, entry1]);
    let gap = ledger_verify(&mut host, "gap_session", 400).unwrap();
    assert_eq!(
        gap.payload,
        json!({
            "available": true,
            "session_id": "gap_session",
            "verdict": "FAIL",
            "reason": "sequence gap detected at index 1: expected 1, got 2"
        })
    );

    // Broken prev_hash linkage at index 1.
    let entry0 = craft_entry("link_session", 0, json!({"n": 0}), &zero);
    let h0 = entry0["entry_hash"].as_str().unwrap().to_string();
    let entry1 = craft_entry("link_session", 1, json!({"n": 1}), &"f".repeat(64));
    write_journal(&tmp, "link_session", &[entry0, entry1]);
    let link = ledger_verify(&mut host, "link_session", 400).unwrap();
    assert_eq!(
        link.payload,
        json!({
            "available": true,
            "session_id": "link_session",
            "verdict": "FAIL",
            "reason": "broken prev_hash linkage at index 1 (seq 1)"
        })
    );

    // Hash mismatch with valid linkage.
    let entry0 = craft_entry("hash_session", 0, json!({"n": 0}), &zero);
    let h0_link = entry0["entry_hash"].as_str().unwrap().to_string();
    let mut entry1 = craft_entry("hash_session", 1, json!({"n": 1}), &h0_link);
    entry1.insert("entry_hash".to_string(), json!("0".repeat(64)));
    write_journal(&tmp, "hash_session", &[entry0, entry1]);
    let hash_fail = ledger_verify(&mut host, "hash_session", 400).unwrap();
    assert_eq!(
        hash_fail.payload,
        json!({
            "available": true,
            "session_id": "hash_session",
            "verdict": "FAIL",
            "reason": "hash mismatch at index 1 (seq 1): tampered data"
        })
    );

    // Tampered first entry reports index 0.
    let mut entry0 = craft_entry("tamper0", 0, json!({"n": 0}), &zero);
    entry0.insert("payload".to_string(), json!({"n": 99}));
    write_journal(&tmp, "tamper0", &[entry0]);
    let zero_fail = ledger_verify(&mut host, "tamper0", 400).unwrap();
    assert_eq!(
        zero_fail.payload["reason"],
        json!("hash mismatch at index 0 (seq 0): tampered data")
    );
    let _ = h0;
}

#[test]
fn atheneum_stub_fetch_verify_store_and_error_branches() {
    let tmp = TempDir::new().unwrap();
    let (_stub, env) = make_stub(&tmp);
    let db = tmp.path().join("stub.db");
    fs::write(&db, b"stub-db").unwrap();

    // Verify with existing DB and empty atheneum response -> INCONCLUSIVE with receipt.
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(env.clone());
    let verify = ledger_verify(&mut host, "empty", 400).unwrap();
    assert_eq!(
        verify.payload,
        json!({
            "available": true,
            "session_id": "empty",
            "verdict": "INCONCLUSIVE",
            "reason": "unknown or empty session chain"
        })
    );
    assert_eq!(verify.receipts().len(), 1);
    let fetch_receipt = &verify.receipts()[0];
    assert!(fetch_receipt.is_seal_valid());
    assert_eq!(
        fetch_receipt.argv,
        vec![
            "atheneum".to_string(),
            "memory-get".to_string(),
            db.to_string_lossy().into_owned(),
            "ledger_empty".to_string(),
            "--scope".to_string(),
            "session".to_string()
        ]
    );

    // Verify fetch with stored chain -> PASS.
    let zero = "0".repeat(64);
    let remote_entry = craft_entry("remote", 0, json!({"hello": "world"}), &zero);
    let chain_value = Value::Array(vec![Value::Object(remote_entry)]);
    let envelope = json!({
        "items": [{"data": {"content": default_json(&chain_value)}}]
    });
    let get_file = tmp.path().join("get-chain.json");
    fs::write(&get_file, default_json(&envelope)).unwrap();
    let mut chain_env = env.clone();
    chain_env.insert("STUB_MODE".to_string(), "get-chain".to_string());
    chain_env.insert(
        "STUB_GET_FILE".to_string(),
        get_file.to_string_lossy().into_owned(),
    );
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(chain_env);
    let verify = ledger_verify(&mut host, "remote", 400).unwrap();
    assert_eq!(
        verify.payload,
        json!({
            "available": true,
            "session_id": "remote",
            "verdict": "PASS",
            "reason": "chain verified successfully",
            "entries": 1
        })
    );
    assert_eq!(verify.receipts().len(), 1);

    // Fetch error (nonzero, stderr does not contain "not found").
    let mut fail_env = env.clone();
    fail_env.insert("STUB_MODE".to_string(), "fail-get".to_string());
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(fail_env);
    let verify = ledger_verify(&mut host, "fail", 400).unwrap();
    assert_eq!(
        verify.payload,
        json!({
            "available": true,
            "error": "atheneum CLI failed to fetch ledger",
            "stderr_tail": "e".repeat(300)
        })
    );
    assert!(!verify.ok());
    assert_eq!(verify.receipts().len(), 1);
    assert!(verify.receipts()[0].is_seal_valid());

    // "not found" fetch error falls through to INCONCLUSIVE with receipt.
    let mut notfound_env = env.clone();
    notfound_env.insert("STUB_MODE".to_string(), "notfound-get".to_string());
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(notfound_env);
    let verify = ledger_verify(&mut host, "nf", 400).unwrap();
    assert_eq!(verify.payload["verdict"], json!("INCONCLUSIVE"));
    assert_eq!(verify.receipts().len(), 1);

    // Store success: local-first journal + memory-get fetch receipt + store receipt.
    let mut store_env = env.clone();
    store_env.insert("STUB_MODE".to_string(), "empty-get".to_string());
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(store_env.clone());
    let append = ledger_append(&mut host, "s", "claim", None, json!({"n": 1}), &[], 400).unwrap();
    assert!(append.ok());
    assert_eq!(
        append.payload,
        json!({
            "available": true,
            "session_id": "s",
            "appended": true,
            "sequence": 0,
            "entry_hash": append.payload["entry_hash"]
        })
    );
    assert_eq!(append.payload["entry_hash"].as_str().unwrap().len(), 64);
    assert_eq!(append.receipts().len(), 2);
    assert_eq!(append.receipts()[0].argv[1], "memory-get");
    assert_eq!(append.receipts()[1].argv[1], "memory-store");
    assert!(append.receipts()[1].is_seal_valid());
    assert_eq!(
        append.receipts()[1].argv[0..4],
        [
            "atheneum".to_string(),
            "memory-store".to_string(),
            db.to_string_lossy().into_owned(),
            "ledger_s".to_string()
        ]
    );
    let stored_chain: Value = serde_json::from_str(&append.receipts()[1].argv[4]).unwrap();
    assert_eq!(stored_chain.as_array().unwrap().len(), 1);
    assert_eq!(stored_chain[0]["entry_hash"], append.payload["entry_hash"]);
    // Second append uses local journal (no memory-get) and stores 2-entry chain.
    let append2 = ledger_append(
        &mut host,
        "s",
        "verdict",
        Some("PASS"),
        json!({"n": 2}),
        &[],
        400,
    )
    .unwrap();
    assert_eq!(append2.payload["sequence"], json!(1));
    assert_eq!(append2.receipts().len(), 1);
    assert_eq!(append2.receipts()[0].argv[1], "memory-store");
    let stored_chain2: Value = serde_json::from_str(&append2.receipts()[0].argv[4]).unwrap();
    assert_eq!(stored_chain2.as_array().unwrap().len(), 2);
    // Verify reads local journal first -> no receipt.
    let verify = ledger_verify(&mut host, "s", 400).unwrap();
    assert_eq!(verify.payload["verdict"], json!("PASS"));
    assert_eq!(verify.payload["entries"], json!(2));
    assert!(verify.receipts().is_empty());

    // Store failure branch still wrote local journal; response carries error.
    let mut fail_store_env = env.clone();
    fail_store_env.insert("STUB_MODE".to_string(), "store-fail".to_string());
    let mut host = LocalLedgerHost::new(tmp.path().to_path_buf(), db.clone());
    host.env = Some(fail_store_env);
    let append = ledger_append(&mut host, "sf", "claim", None, json!({"n": 1}), &[], 400).unwrap();
    assert_eq!(
        append.payload,
        json!({
            "available": true,
            "error": "atheneum CLI failed to store ledger",
            "returncode": 3,
            "stderr_tail": "e".repeat(300)
        })
    );
    assert!(!append.ok());
    assert_eq!(append.receipts().len(), 2);
    assert!(tmp.path().join(".gkh/ledger/sf.jsonl").exists());
    assert_eq!(append.receipts().last().unwrap().returncode, 3);
}
