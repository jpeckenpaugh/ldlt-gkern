use gkh_core_rs::json::{default_json, pretty_json};
use gkh_core_rs::receipts::CommandReceipt;
use gkh_core_rs::responses::{
    enforce_budget, estimate, make_response, shrink, truncation_note, Provenance, Response,
    ESTIMATE_METHOD,
};
use serde_json::{json, Map, Value};

fn probe_receipt() -> CommandReceipt {
    CommandReceipt::new(
        vec!["probe".to_string(), "arg".to_string()],
        "/fixture/cwd".to_string(),
        0,
        "ok".to_string(),
        String::new(),
        "2026-01-01T00:00:00+00:00".to_string(),
        5,
    )
    .seal("")
}

fn fixture_payload() -> Value {
    let items: Vec<Value> = (0..12)
        .map(|i| Value::String(format!("item-{i}-{}", "x".repeat(24))))
        .collect();
    let mut map = Map::new();
    map.insert("ok".to_string(), Value::Bool(true));
    map.insert("items".to_string(), Value::Array(items));
    map.insert("note".to_string(), Value::String("y".repeat(220)));
    let mut nested = Map::new();
    nested.insert("flag".to_string(), Value::Bool(false));
    nested.insert("count".to_string(), Value::from(12));
    map.insert("nested".to_string(), Value::Object(nested));
    Value::Object(map)
}

fn dbs_fixture() -> Map<String, Value> {
    let mut dbs = Map::new();
    dbs.insert(
        "atheneum".to_string(),
        Value::String("/fixture/atheneum.db".to_string()),
    );
    dbs
}

#[test]
fn estimate_method_constant_is_exact() {
    assert_eq!(
        ESTIMATE_METHOD,
        "len(json.dumps(payload)) // 4 — heuristic chars-to-tokens estimate"
    );
    assert_eq!(estimate(&json!({"ok": true, "value": 7})), 6);
    assert_eq!(
        estimate(&json!({"note": "é—😀"})),
        (default_json(&json!({"note": "é—😀"})).chars().count() / 4) as i64
    );
}

#[test]
fn enforce_budget_budget_40_exact_payload_and_key_order() {
    let mut payload = fixture_payload();
    let truncated = enforce_budget(&mut payload, 40);
    assert!(truncated);
    let obj = payload.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "ok",
            "items",
            "note",
            "nested",
            "truncated",
            "truncation_note"
        ]
    );
    assert_eq!(obj["items"], json!(["item-0-xxxxxxxxxxxxxxxxxxxxxxxx"]));
    assert_eq!(obj["note"], json!("y".repeat(55)));
    assert_eq!(obj["truncated"], json!(true));
    assert_eq!(
        obj["truncation_note"],
        json!("payload exceeded budget=40 tokens (len(json.dumps(payload)) // 4 \u{2014} heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest.")
    );
    assert_eq!(
        truncation_note(40),
        "payload exceeded budget=40 tokens (len(json.dumps(payload)) // 4 \u{2014} heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."
    );
    assert_eq!(estimate(&payload), 106);
}

#[test]
fn enforce_budget_tie_keeps_first_list_and_string_shrink_skips_note() {
    let mut payload: Value =
        serde_json::from_str(r#"{"a":["xxxxxxxxxxxxxxxxxxxx","yyyyyyyyyyyyyyyyyyyy"],"b":["zzzzzzzzzzzzzzzzzzzz","wwwwwwwwwwwwwwwwwwww"]}"#)
            .unwrap();
    assert_eq!(estimate(&payload), 27);
    assert!(shrink(&mut payload, 24));
    assert_eq!(
        default_json(&payload),
        r#"{"a": ["xxxxxxxxxxxxxxxxxxxx"], "b": ["zzzzzzzzzzzzzzzzzzzz", "wwwwwwwwwwwwwwwwwwww"]}"#
    );

    let mut payload: Value = serde_json::from_str(&format!(
        r#"{{"s1":"{}","s2":"{}","truncation_note":"{}"}}"#,
        "A".repeat(200),
        "B".repeat(200),
        "N".repeat(200)
    ))
    .unwrap();
    assert_eq!(estimate(&payload), 160);
    assert!(shrink(&mut payload, 100));
    let obj = payload.as_object().unwrap();
    assert_eq!(obj["s1"].as_str().unwrap().chars().count(), 50);
    assert_eq!(obj["s2"].as_str().unwrap().chars().count(), 100);
    assert_eq!(
        obj["truncation_note"].as_str().unwrap().chars().count(),
        200
    );
    assert_eq!(obj["s1"].as_str().unwrap(), "A".repeat(50));
    assert!(obj["s1"].as_str().unwrap().chars().all(|c| c == 'A'));
    assert_eq!(obj["s2"].as_str().unwrap(), "B".repeat(100));

    let mut payload: Value = serde_json::from_str(&format!(
        r#"{{"s1":"{}","s2":"{}","truncation_note":"{}"}}"#,
        "A".repeat(200),
        "B".repeat(200),
        "N".repeat(200)
    ))
    .unwrap();
    assert!(shrink(&mut payload, 130));
    let obj = payload.as_object().unwrap();
    assert_eq!(obj["s1"].as_str().unwrap().chars().count(), 100);
    assert_eq!(obj["s2"].as_str().unwrap().chars().count(), 100);
    assert_eq!(
        obj["truncation_note"].as_str().unwrap().chars().count(),
        200
    );
}

#[test]
fn enforce_budget_existing_note_and_truncated_key_order() {
    let mut payload: Value = serde_json::from_str(&format!(
        r#"{{"s1":"{}","s2":"{}","truncation_note":"{}"}}"#,
        "A".repeat(200),
        "B".repeat(200),
        "N".repeat(200)
    ))
    .unwrap();
    assert!(enforce_budget(&mut payload, 65));
    let obj = payload.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["s1", "s2", "truncation_note", "truncated"]);
    assert_eq!(obj["s1"], json!("A".repeat(50)));
    assert_eq!(obj["s2"], json!("B".repeat(50)));
    assert_eq!(obj["truncation_note"], json!(truncation_note(65)));
    assert_eq!(obj["truncated"], json!(true));

    let mut payload: Value = serde_json::from_str(&format!(
        r#"{{"truncated":false,"items":["{}","{}"],"note":"{}"}}"#,
        "a".repeat(100),
        "b".repeat(100),
        "c".repeat(200)
    ))
    .unwrap();
    assert!(enforce_budget(&mut payload, 20));
    let obj = payload.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["truncated", "items", "note", "truncation_note"]);
    assert_eq!(obj["truncated"], json!(true));
}

#[test]
fn enforce_budget_tiny_budget_marker_floor() {
    let mut payload = json!({"items": ["x".repeat(100), "y".repeat(100)], "note": "z".repeat(200)});
    assert!(enforce_budget(&mut payload, 10));
    let obj = payload.as_object().unwrap();
    assert_eq!(obj["truncated"], json!(true));
    assert_eq!(obj["truncation_note"], json!(truncation_note(10)));
    // Marker floor may exceed the tiny budget; it is never removed.
    assert!(estimate(&payload) > 10);
    assert_eq!(estimate(&payload), 109);
    assert_eq!(obj["items"], json!(["x".repeat(100)]));
    assert_eq!(obj["note"], json!("z".repeat(50)));
}

#[test]
fn make_response_budgeted_and_untruncated() {
    let receipt = probe_receipt();
    assert!(receipt.is_seal_valid());

    let mut truncated_payload = fixture_payload();
    let response = make_response(
        "demo",
        truncated_payload.clone(),
        vec![receipt.clone()],
        dbs_fixture(),
        Some("deadbeef".to_string()),
        40,
    );
    enforce_budget(&mut truncated_payload, 40);
    assert_eq!(response.payload, truncated_payload);
    assert_eq!(response.verb, "demo");
    assert_eq!(response.token_estimate, 106);
    assert!(response.truncated);
    assert!(response.ok());
    assert_eq!(
        response.repr_string(),
        "<Response demo: ~106 tok (budget 40) truncated, 1 receipts>"
    );
    assert_eq!(response.str_string(), pretty_json(&response.payload));
    assert!(response
        .str_string()
        .contains("\\u2014 heuristic chars-to-tokens estimate"));
    assert_eq!(response.slice_chars(0, 10), "{\n  \"ok\": ");
    assert_eq!(response.receipts().len(), 1);
    assert_eq!(response.get("ok"), Some(&json!(true)));
    assert_eq!(
        response.get_or("__definitely_missing__", json!("fallback")),
        json!("fallback")
    );
    assert!(!response.contains_key("__definitely_missing__"));
    assert_eq!(
        response.payload.as_object().unwrap()["truncation_note"],
        json!(truncation_note(40))
    );

    let dict = response.to_dict();
    let keys: Vec<&str> = dict.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "verb",
            "payload",
            "token_estimate",
            "estimate_method",
            "budget",
            "truncated",
            "provenance"
        ]
    );
    assert_eq!(dict["estimate_method"], json!(ESTIMATE_METHOD));
    assert_eq!(dict["budget"], json!(40));
    let prov = dict["provenance"].as_object().unwrap();
    let prov_keys: Vec<&str> = prov.keys().map(String::as_str).collect();
    assert_eq!(prov_keys, vec!["commands", "timestamp", "dbs", "git_head"]);
    assert_eq!(prov["git_head"], json!("deadbeef"));

    let response = make_response(
        "demo",
        fixture_payload(),
        vec![receipt],
        dbs_fixture(),
        Some("deadbeef".to_string()),
        5000,
    );
    assert_eq!(response.token_estimate, 179);
    assert!(!response.truncated);
    assert_eq!(
        response.repr_string(),
        "<Response demo: ~179 tok (budget 5000), 1 receipts>"
    );
    assert!(response.get("truncated").is_none());
    assert!(response.get("truncation_note").is_none());
    assert_eq!(response.str_string(), pretty_json(&response.payload));
    assert_eq!(response.slice_chars(0, 10), "{\n  \"ok\": ");
}

#[test]
fn response_ok_uses_python_truthiness() {
    for falsey in [
        json!({"error": null}),
        json!({"error": false}),
        json!({"error": 0}),
        json!({"error": ""}),
        json!({"error": []}),
        json!({"error": {}}),
        json!({"ok": true}),
    ] {
        let response = make_response("v", falsey, vec![], Map::new(), None, 400);
        assert!(response.ok());
    }
    let response = make_response("v", json!({"error": "boom"}), vec![], Map::new(), None, 400);
    assert!(!response.ok());
}

#[test]
fn provenance_validation_and_ordering() {
    let err = Provenance::new(vec![], String::new(), Map::new(), None).unwrap_err();
    assert_eq!(err.error_type_name(), "KernelError");
    assert_eq!(err.message(), "Provenance requires a non-empty timestamp.");

    let receipt_value = json!({
        "argv": ["probe"],
        "cwd": "/fixture/cwd",
        "returncode": 0,
        "stdout": "ok",
        "stderr": "",
        "started_at": "2026-01-01T00:00:00+00:00",
        "duration_ms": 5,
        "timed_out": false
    });

    let err =
        Provenance::from_raw(&json!(17), &json!([receipt_value]), Map::new(), None).unwrap_err();
    assert_eq!(err.message(), "Provenance requires a non-empty timestamp.");

    for commands in [
        json!(null),
        json!([1]),
        json!([{"not": "receipt"}]),
        json!("nope"),
    ] {
        let err = Provenance::from_raw(
            &json!("2026-01-01T00:00:00+00:00"),
            &commands,
            Map::new(),
            None,
        )
        .unwrap_err();
        assert_eq!(err.error_type_name(), "KernelError");
        assert_eq!(
            err.message(),
            "Provenance.commands must be a list of CommandReceipt objects; hand-written provenance is a kernel bug."
        );
    }

    let provenance = Provenance::from_raw(
        &json!("2026-01-02T03:04:05+00:00"),
        &json!([receipt_value]),
        dbs_fixture(),
        Some("deadbeef".to_string()),
    )
    .unwrap();
    let dict = provenance.to_dict();
    let keys: Vec<&str> = dict.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["commands", "timestamp", "dbs", "git_head"]);
    assert_eq!(dict["commands"].as_array().unwrap().len(), 1);
    assert_eq!(dict["commands"][0]["stdin"], json!(""));
    assert_eq!(dict["commands"][0]["sha256"], json!(""));
    assert_eq!(dict["commands"][0]["prev_sha256"], json!(""));
    assert_eq!(dict["git_head"], json!("deadbeef"));

    let response = Response {
        verb: "demo".to_string(),
        payload: json!({"ok": true}),
        provenance,
        token_estimate: 1,
        budget: 400,
        truncated: false,
        estimate_method: ESTIMATE_METHOD.to_string(),
    };
    assert!(response.ok());
    assert_eq!(response.to_dict()["verb"], json!("demo"));
    assert_eq!(
        response.repr_string(),
        "<Response demo: ~1 tok (budget 400), 1 receipts>"
    );
}
