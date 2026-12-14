mod common;

use gkh_adapter_host::budget::{enforce_budget, estimate, shrink, truncation_note};
use gkh_adapter_host::receipt::{
    canonical_json_string, format_rfc3339_utc_micros, now_rfc3339_micros, CommandReceipt,
};
use serde_json::{json, Value};

#[test]
fn canonical_json_matches_python_ensure_ascii() {
    let raw = r#"{"z":{"k":-3},"a":"\u0001\u007f\u2028caf\u00e9 \ud83d\ude00 \"\\/","b":["x",null,true,false,12]}"#;
    let v: Value = serde_json::from_str(raw).unwrap();
    let expected = r#"{"a":"\u0001\u007f\u2028caf\u00e9 \ud83d\ude00 \"\\/","b":["x",null,true,false,12],"z":{"k":-3}}"#;
    assert_eq!(canonical_json_string(&v), expected);
    assert_eq!(canonical_json_string(&v).len(), expected.len());
    // Control-character named escapes and slash not escaped.
    let v2 = json!({"s": "a/b\"c\\d\x08\x0c\n\r\t"});
    assert_eq!(
        canonical_json_string(&v2),
        r#"{"s":"a/b\"c\\d\b\f\n\r\t"}"#
    );
    // Surrogate pair for astral code points.
    let v3 = json!({"emoji": "\u{1F600}"});
    assert_eq!(canonical_json_string(&v3), r#"{"emoji":"\ud83d\ude00"}"#);
}

#[test]
fn receipt_seal_matches_python_oracle_vectors() {
    let mut r1 = CommandReceipt::new_unsealed(
        vec![
            "git".into(),
            "status".into(),
            "--porcelain".into(),
            "-b".into(),
        ],
        "/tmp/ws".into(),
        0,
        "## main\n M a.txt\n".into(),
        "".into(),
        "2026-01-01T00:00:00.000000+00:00".into(),
        12,
        false,
        "".into(),
        "".into(),
    );
    let h1 = r1.seal();
    assert_eq!(
        h1,
        "956eea609eacffa691d4e3800343d2e5a19056881ea4688972a657d50a45459d"
    );
    assert!(CommandReceipt::verify_value(&r1.to_value()));

    let mut r2 = CommandReceipt::new_unsealed(
        vec![
            "git".into(),
            "status".into(),
            "--porcelain".into(),
            "-b".into(),
        ],
        "/tmp/ws/caf\u{e9}-\u{1F600}".into(),
        0,
        "line\u{2028}\u{7f}\u{1}\u{1F600}\n".into(),
        "".into(),
        "2026-01-01T00:00:00.000000+00:00".into(),
        12,
        false,
        "hello\n".into(),
        h1.clone(),
    );
    let h2 = r2.seal();
    assert_eq!(
        h2,
        "c0ea4f26d0d3226db8a4bf1b7feb6ad0ee2713d724831465d2897449e0306130"
    );
    let v2 = r2.to_value();
    assert!(CommandReceipt::verify_value(&v2));
    assert_eq!(v2["prev_sha256"], h1);
    // Tampering invalidates seal verification.
    let mut bad = v2.clone();
    bad["stdout"] = json!("tampered");
    assert!(!CommandReceipt::verify_value(&bad));
}

#[test]
fn timestamp_formatting_known_epochs() {
    assert_eq!(
        format_rfc3339_utc_micros(0, 0),
        "1970-01-01T00:00:00.000000+00:00"
    );
    assert_eq!(
        format_rfc3339_utc_micros(1_767_225_600, 123_456),
        "2026-01-01T00:00:00.123456+00:00"
    );
    assert_eq!(
        format_rfc3339_utc_micros(951_782_400, 1),
        "2000-02-29T00:00:00.000001+00:00"
    );
    let now = now_rfc3339_micros();
    assert_eq!(now.len(), 32, "now={}", now);
    assert!(now.ends_with("+00:00"));
    let bytes = now.as_bytes();
    assert_eq!(bytes[4], b'-');
    assert_eq!(bytes[10], b'T');
}

#[test]
fn estimate_is_canonical_len_div_4() {
    let v = json!({"a": "caf\u{e9}", "b": [1, 2, 3]});
    let canon = canonical_json_string(&v);
    assert_eq!(estimate(&v), (canon.len() / 4) as u64);
}

#[test]
fn shrink_pops_longest_list_lexicographic_tie() {
    let mut v = json!({"a": [1, 2], "b": [3, 4]});
    assert_eq!(canonical_json_string(&v), r#"{"a":[1,2],"b":[3,4]}"#);
    let after_a = json!({"a": [1], "b": [3, 4]});
    let budget = estimate(&after_a);
    assert!(estimate(&v) > budget);
    let truncated = shrink(&mut v, budget);
    assert!(truncated);
    assert_eq!(v, after_a);
}

#[test]
fn shrink_picks_longest_list_not_first() {
    let mut v = json!({"a": ["1111"], "b": ["aaaa", "bbbb", "cccc"]});
    let expected = json!({"a": ["1111"], "b": ["aaaa", "bbbb"]});
    let budget = estimate(&expected);
    assert!(estimate(&v) > budget);
    let tr = shrink(&mut v, budget);
    assert!(tr);
    assert_eq!(v, expected);
}

#[test]
fn shrink_skips_truncation_note_strings() {
    let note = "n".repeat(1000);
    let s = "s".repeat(200);
    let mut v = json!({"truncation_note": note, "s": s});
    let tr = shrink(&mut v, 5);
    assert!(tr);
    assert_eq!(v["truncation_note"], Value::String("n".repeat(1000)));
    let s2 = v["s"].as_str().unwrap();
    assert!(s2.len() < 200 && s2.len() > 0);
    assert!(s2.chars().all(|c| c == 's'));
}

#[test]
fn shrink_respects_len1_and_80_char_floor() {
    let mut v = json!({"items": ["short"], "s": "x".repeat(80)});
    let tr = shrink(&mut v, 1);
    assert!(!tr);
    assert_eq!(v["items"], json!(["short"]));
    assert_eq!(v["s"].as_str().unwrap().chars().count(), 80);
}

#[test]
fn enforce_budget_adds_marker_and_respects_utf8_codepoints() {
    let long = "\u{1F600}".repeat(200); // 200 code points, 800 UTF-8 bytes
    let mut v = json!({"available": true, "path": "/ws", "status": long});
    let truncated = enforce_budget(&mut v, 30);
    assert!(truncated);
    assert_eq!(v["truncated"], json!(true));
    assert_eq!(v["truncation_note"], json!(truncation_note(30)));
    let note = truncation_note(30);
    assert!(note.contains("canonical compact JSON UTF-8 bytes // 4 \u{2014} heuristic"));
    assert!(note.contains("budget=30"));
    let status = v["status"].as_str().unwrap();
    assert!(!status.is_empty());
    assert!(status.chars().all(|c| c == '\u{1F600}'));
    assert!(status.chars().count() < 200);
    assert!(status.chars().count() <= 200 / 2);
    let mut v3 = v.clone();
    let _ = enforce_budget(&mut v3, 30);
    assert_eq!(v3["truncation_note"], json!(note));
    assert_eq!(v3["truncated"], json!(true));
}

#[test]
fn enforce_budget_noop_when_within_budget() {
    let mut v = json!({"available": true, "path": "/ws", "status": "## main\n"});
    let before = canonical_json_string(&v);
    let tr = enforce_budget(&mut v, 5000);
    assert!(!tr);
    assert_eq!(canonical_json_string(&v), before);
    assert!(v.get("truncated").is_none());
    assert!(v.get("truncation_note").is_none());
}

#[test]
fn enforce_budget_tiny_floor_keeps_marker() {
    let mut v = json!({
        "available": true,
        "path": "/ws",
        "status": "## main\n".to_string() + &"x".repeat(200)
    });
    let tr = enforce_budget(&mut v, 1);
    assert!(tr);
    assert_eq!(
        v["truncation_note"],
        json!("payload exceeded budget=1 tokens (canonical compact JSON UTF-8 bytes // 4 \u{2014} heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest.")
    );
}
