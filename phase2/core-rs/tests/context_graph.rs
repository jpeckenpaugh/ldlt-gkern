use gkh_core_rs::context_graph::{ContextGraph, ThreadStatus};
use gkh_core_rs::json::default_json;
use gkh_core_rs::sqlite::{libversion, Connection, Step};
use serde_json::{json, Map, Value};
use std::fs;
use tempfile::TempDir;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../experiments/conformance/cases/context_graph_archive.json"
    ))
    .unwrap()
}

fn payload_map(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn fixture_graph() -> ContextGraph {
    let fixture = fixture();
    let input = &fixture["input"];
    let mut graph = ContextGraph::new(input["session_id"].as_str().unwrap());
    let invariants: Vec<String> = input["invariants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    graph.set_root_invariants(invariants);
    let thread_invariants: Vec<String> = input["thread_invariants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    graph.open_thread(
        input["thread_id"].as_str().unwrap(),
        input["thread_title"].as_str().unwrap(),
        Some(thread_invariants),
    );
    for node in input["nodes"].as_array().unwrap() {
        graph
            .add_node(
                node["node_id"].as_str().unwrap(),
                node["kind"].as_str().unwrap(),
                node["label"].as_str().unwrap(),
                Some(payload_map(&node["payload"])),
                None,
            )
            .unwrap();
    }
    let edge = &input["edge"];
    graph
        .add_edge(
            edge["from"].as_str().unwrap(),
            edge["to"].as_str().unwrap(),
            edge["relation"].as_str().unwrap(),
            edge["weight"].as_f64().unwrap(),
        )
        .unwrap();
    graph
}

#[test]
fn sqlite_ffi_links_system_library() {
    let version = libversion();
    assert!(!version.is_empty());
    let mut parts = version.split('.');
    assert!(parts.next().unwrap().parse::<u32>().is_ok());
}

#[test]
fn fixture_compile_export_archive_rows_and_recall() {
    let fixture = fixture();
    let expected = &fixture["expected"];
    let input = &fixture["input"];
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".gkh").join("archive.db");
    let db_str = db_path.to_string_lossy().into_owned();

    let mut graph = fixture_graph();
    let thread_id = input["thread_id"].as_str().unwrap();
    assert_eq!(
        graph.threads.get(thread_id).unwrap().status.as_str(),
        expected["thread_status_before_close"]
    );
    let full = graph.compile_context(input["full_max_tokens"].as_i64().unwrap());
    assert_eq!(full, expected["compiled_full"].as_str().unwrap());
    let pruned = graph.compile_context(input["pruned_max_tokens"].as_i64().unwrap());
    assert_eq!(pruned, expected["compiled_pruned"].as_str().unwrap());

    let exported = Value::Object(graph.export_subthread(thread_id).unwrap());
    let expected_export = &expected["exported"];
    for key in [
        "thread_id",
        "title",
        "status",
        "invariants",
        "node_ids",
        "summary",
        "created_at",
        "closed_at",
    ] {
        if key == "created_at" {
            let created = exported[key].as_str().unwrap();
            assert!(
                created.starts_with("20") && created.ends_with("+00:00"),
                "created_at: {created}"
            );
            continue;
        }
        assert_eq!(exported[key], expected_export[key], "export key {key}");
    }
    assert_eq!(
        exported
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "thread_id",
            "title",
            "status",
            "invariants",
            "node_ids",
            "summary",
            "created_at",
            "closed_at",
            "nodes",
            "edges"
        ]
    );
    assert_eq!(exported["edges"], expected["exported"]["edges"]);
    assert_eq!(exported["nodes"].as_array().unwrap().len(), 4);
    assert_eq!(exported["nodes"][0]["node_id"], json!("n1"));
    let node_keys: Vec<&str> = exported["nodes"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        node_keys,
        vec![
            "node_id",
            "kind",
            "label",
            "payload",
            "thread_id",
            "created_at"
        ]
    );
    let edge_keys: Vec<&str> = exported["edges"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        edge_keys,
        vec!["from_node", "to_node", "relation", "weight"]
    );
    assert_eq!(exported["edges"][0]["weight"], json!(1.0));

    let card = graph
        .close_thread(thread_id, input["summary"].as_str().unwrap(), Some(&db_str))
        .unwrap();
    assert_eq!(card, expected["summary_card"].as_str().unwrap());
    assert_eq!(graph.active_thread_id, None);
    assert!(db_path.exists());
    assert_eq!(
        graph.threads.get(thread_id).unwrap().status.as_str(),
        expected["thread_status_after_open"]
    );

    // Inspect the actual SQLite schema/columns/rows.
    let conn = Connection::open(&db_path).unwrap();
    let mut stmt = conn.prepare("PRAGMA table_info(threads_archive)").unwrap();
    let mut thread_columns = Vec::new();
    while let Step::Row = stmt.step().unwrap() {
        thread_columns.push(stmt.column_text(1).unwrap());
    }
    stmt.finalize().unwrap();
    assert_eq!(
        thread_columns,
        vec![
            "thread_id",
            "session_id",
            "title",
            "status",
            "summary",
            "invariants",
            "node_ids",
            "created_at",
            "closed_at"
        ]
    );
    let mut stmt = conn
        .prepare("PRAGMA table_info(thread_nodes_archive)")
        .unwrap();
    let mut node_columns = Vec::new();
    while let Step::Row = stmt.step().unwrap() {
        node_columns.push(stmt.column_text(1).unwrap());
    }
    stmt.finalize().unwrap();
    assert_eq!(
        node_columns,
        vec![
            "node_id",
            "thread_id",
            "kind",
            "label",
            "payload",
            "created_at"
        ]
    );

    let mut stmt = conn
        .prepare(
            "SELECT thread_id, session_id, title, status, summary, invariants, node_ids, created_at, closed_at \
             FROM threads_archive ORDER BY thread_id",
        )
        .unwrap();
    let mut rows = Vec::new();
    while let Step::Row = stmt.step().unwrap() {
        rows.push((0..9).map(|i| stmt.column_text(i)).collect::<Vec<_>>());
    }
    stmt.finalize().unwrap();
    assert_eq!(rows.len(), 1);
    let row: Vec<String> = rows[0].iter().map(|v| v.clone().unwrap()).collect();
    let expected_row = expected["threads_rows"][0].as_array().unwrap();
    for idx in 0..7 {
        assert_eq!(json!(row[idx]), expected_row[idx], "threads row col {idx}");
    }
    assert!(row[7].starts_with("20") && row[7].ends_with("+00:00"));
    assert!(row[8].starts_with("20") && row[8].ends_with("+00:00"));

    let mut stmt = conn
        .prepare(
            "SELECT node_id, thread_id, kind, label, payload, created_at \
             FROM thread_nodes_archive ORDER BY rowid",
        )
        .unwrap();
    let mut node_rows = Vec::new();
    while let Step::Row = stmt.step().unwrap() {
        node_rows.push((0..6).map(|i| stmt.column_text(i)).collect::<Vec<_>>());
    }
    stmt.finalize().unwrap();
    assert_eq!(node_rows.len(), 4);
    let expected_node_rows = expected["node_rows"].as_array().unwrap();
    for (row_idx, expected_node_row) in expected_node_rows.iter().enumerate() {
        let cols = &node_rows[row_idx];
        for col in 0..5 {
            assert_eq!(
                json!(cols[col].clone().unwrap()),
                expected_node_row[col],
                "node row {row_idx} col {col}"
            );
        }
        let created = cols[5].clone().unwrap();
        assert!(created.starts_with("20") && created.ends_with("+00:00"));
    }

    // Text affinity: every archived non-NULL column is stored as TEXT.
    let mut stmt = conn
        .prepare(
            "SELECT typeof(thread_id), typeof(session_id), typeof(title), typeof(status), \
                    typeof(summary), typeof(invariants), typeof(node_ids), typeof(created_at), \
                    typeof(closed_at) FROM threads_archive",
        )
        .unwrap();
    let mut thread_count = 0;
    while let Step::Row = stmt.step().unwrap() {
        for col in 0..9 {
            assert_eq!(stmt.column_text(col).unwrap(), "text");
        }
        thread_count += 1;
    }
    stmt.finalize().unwrap();
    assert_eq!(thread_count, 1);
    let mut stmt = conn
        .prepare(
            "SELECT typeof(node_id), typeof(thread_id), typeof(kind), typeof(label), \
                    typeof(payload), typeof(created_at) FROM thread_nodes_archive",
        )
        .unwrap();
    let mut node_count = 0;
    while let Step::Row = stmt.step().unwrap() {
        for col in 0..6 {
            assert_eq!(stmt.column_text(col).unwrap(), "text");
        }
        node_count += 1;
    }
    stmt.finalize().unwrap();
    assert_eq!(node_count, 4);

    // Recall in a fresh graph loads the thread AND its archived nodes.
    let mut fresh = ContextGraph::new(input["session_id"].as_str().unwrap());
    let recalled = fresh.recall_thread(thread_id, Some(&db_str)).unwrap();
    assert_eq!(recalled.thread_id, thread_id);
    assert_eq!(recalled.status, ThreadStatus::Archived);
    assert_eq!(
        recalled.summary.as_deref(),
        Some(input["summary"].as_str().unwrap())
    );
    assert_eq!(
        recalled.invariants,
        vec!["Tier 0 invariants are non-negotiable".to_string()]
    );
    assert_eq!(recalled.node_ids, vec!["n1", "n2", "n3", "n4"]);
    assert!(fresh.threads.contains_key(thread_id));
    assert!(fresh.nodes.contains_key("n2"));
    assert_eq!(fresh.nodes.len(), 4);

    let inspected = Value::Object(fresh.inspect_node("n2", Some(&db_str)).unwrap());
    assert_eq!(inspected["node_id"], json!("n2"));
    assert_eq!(inspected["thread_id"], json!(thread_id));
    assert_eq!(
        inspected["payload"],
        graph.nodes.get("n2").unwrap().payload_to_value()
    );

    // Inspect without prior recall caches the node in memory.
    let mut fresh2 = ContextGraph::new("other");
    let inspected = Value::Object(fresh2.inspect_node("n1", Some(&db_str)).unwrap());
    assert_eq!(inspected["kind"], json!("symbol"));
    assert!(fresh2.nodes.contains_key("n1"));
}

trait NodePayloadExt {
    fn payload_to_value(&self) -> Value;
}

impl NodePayloadExt for gkh_core_rs::context_graph::ContextNode {
    fn payload_to_value(&self) -> Value {
        Value::Object(self.payload.clone())
    }
}

#[test]
fn compiled_after_close_matches_oracle_strings() {
    let mut graph = ContextGraph::new("s");
    graph.set_root_invariants(vec![
        "Never fabricate receipts".to_string(),
        "Keep edits inside workspace".to_string(),
    ]);
    graph.open_thread(
        "t-budget",
        "Budget compiler investigation",
        Some(vec!["Tier 0 invariants are non-negotiable".to_string()]),
    );
    let mut n1 = Map::new();
    n1.insert("file".to_string(), json!("context_graph.py"));
    n1.insert("line".to_string(), json!(590));
    graph
        .add_node(
            "n1",
            "symbol",
            "ContextGraph.compile_context",
            Some(n1),
            None,
        )
        .unwrap();
    let mut n2 = Map::new();
    n2.insert("exit_code".to_string(), json!(0));
    n2.insert("stdout".to_string(), json!("OK zzz"));
    graph
        .add_node(
            "n2",
            "receipt",
            "pytest tests/test_context_graph.py",
            Some(n2),
            None,
        )
        .unwrap();
    let mut n3 = Map::new();
    n3.insert("reason".to_string(), json!("deterministic pruning"));
    graph
        .add_node(
            "n3",
            "decision",
            "Use L0 cards when Tier 2 exceeds budget",
            Some(n3),
            None,
        )
        .unwrap();
    let mut n4 = Map::new();
    n4.insert("exit_code".to_string(), json!(0));
    n4.insert("stdout".to_string(), json!("wwww"));
    graph
        .add_node("n4", "receipt", "audit pass", Some(n4), None)
        .unwrap();
    graph.add_edge("n3", "n1", "modifies", 1.0).unwrap();
    graph
        .close_thread(
            "t-budget",
            "Verified budget pruning and archive round-trip",
            None,
        )
        .unwrap();
    let expected = "[TIER 0: ROOT INVARIANTS]\n- Never fabricate receipts\n- Keep edits inside workspace\n\n[TIER 1: ACTIVE THREAD & MIND-MAP]\nNo active thread.\n  [Thread:t-budget (ARCHIVED)] Budget compiler investigation -> Verified budget pruning and archive round-trip\n\n[TIER 2: WORKING SET & OBSERVATIONS]\n• [symbol:n1] ContextGraph.compile_context\n  Payload: {\"file\": \"context_graph.py\", \"line\": 590}\n• [receipt:n2] pytest tests/test_context_graph.py\n  Payload: {\"exit_code\": 0, \"stdout\": \"OK zzz\"}\n• [decision:n3] Use L0 cards when Tier 2 exceeds budget\n  Payload: {\"reason\": \"deterministic pruning\"}\n• [receipt:n4] audit pass\n  Payload: {\"exit_code\": 0, \"stdout\": \"wwww\"}";
    assert_eq!(graph.compile_context(4096), expected);
}

#[test]
fn empty_compile_and_tier_math_boundaries() {
    let graph = ContextGraph::new("default");
    assert_eq!(
        graph.compile_context(4096),
        "[TIER 0: ROOT INVARIANTS]\n\n[TIER 1: ACTIVE THREAD & MIND-MAP]\nNo active thread.\n\n[TIER 2: WORKING SET & OBSERVATIONS]"
    );

    let mut big = ContextGraph::new("s");
    let mut payload = Map::new();
    payload.insert("data".to_string(), json!("x".repeat(400)));
    for idx in 0..4 {
        big.add_node(
            &format!("n{idx}"),
            "decision",
            "label",
            Some(payload.clone()),
            None,
        )
        .unwrap();
    }
    let tier0 = "[TIER 0: ROOT INVARIANTS]";
    let tier1 = "[TIER 1: ACTIVE THREAD & MIND-MAP]\nNo active thread.";
    let used = ((tier0.chars().count() + tier1.chars().count()) / 4) as i64;
    let sum: i64 = big.nodes.iter().map(|(_, n)| n.estimated_tokens()).sum();
    assert!(sum >= 100);
    let full = big.compile_context(used + 200 + sum);
    assert!(full.contains("  Payload: {\"data\": \"xxxx"));
    assert!(full.contains("• [decision:n0] label"));
    let pruned = big.compile_context(used + 200 + sum - 1);
    assert!(!pruned.contains("  Payload:"));
    assert!(pruned.contains("• [decision:n0] label"));

    let mut tiny = ContextGraph::new("s");
    tiny.add_node("t1", "a", "b", None, None).unwrap();
    let with_zero_budget = tiny.compile_context(0);
    assert!(with_zero_budget.contains("• [a:t1] b"));

    let mut huge = ContextGraph::new("s");
    let mut huge_payload = Map::new();
    huge_payload.insert("data".to_string(), json!("x".repeat(1000)));
    huge.add_node("h1", "receipt", "big", Some(huge_payload), None)
        .unwrap();
    let pruned = huge.compile_context(0);
    assert!(!pruned.contains("  Payload:"));
    assert!(pruned.contains("• [receipt:h1] big"));
}

#[test]
fn node_and_thread_cards_and_errors() {
    let mut node_payload = Map::new();
    node_payload.insert("exit_code".to_string(), json!(true));
    let mut graph = ContextGraph::new("s");
    let node = graph
        .add_node("n1", "receipt", "cmd", Some(node_payload), None)
        .unwrap();
    assert_eq!(node.to_l0_card(), "[receipt:n1] cmd [exit:True]");
    assert_eq!(
        node.estimated_tokens(),
        ((format!("receipt:cmd {}", default_json(&json!({"exit_code": true})))
            .chars()
            .count()
            / 4) as i64)
            .max(1)
    );
    let mut null_payload = Map::new();
    null_payload.insert("exit_code".to_string(), Value::Null);
    let node2 = graph
        .add_node("n2", "receipt", "cmd", Some(null_payload), None)
        .unwrap();
    assert_eq!(node2.to_l0_card(), "[receipt:n2] cmd [exit:None]");
    let node3 = graph.add_node("n3", "symbol", "thing", None, None).unwrap();
    assert_eq!(node3.to_l0_card(), "[symbol:n3] thing");
    assert!(node3.payload.is_empty());

    let thread = graph.open_thread("t1", "Title", Some(vec!["i1".to_string()]));
    assert_eq!(
        thread.to_summary_card(),
        "[Thread:t1 (OPEN)] Title -> No summary recorded."
    );
    assert_eq!(graph.active_thread_id.as_deref(), Some("t1"));
    // Empty thread_id falls back to the active thread.
    let node4 = graph
        .add_node("n4", "action", "lbl", None, Some(String::new()))
        .unwrap();
    assert_eq!(node4.thread_id.as_deref(), Some("t1"));
    assert_eq!(
        graph.threads.get("t1").unwrap().node_ids,
        vec!["n4".to_string()]
    );
    // Explicit thread id not in threads: node still records tid, no append.
    let node5 = graph
        .add_node("n5", "action", "lbl", None, Some("ghost".to_string()))
        .unwrap();
    assert_eq!(node5.thread_id.as_deref(), Some("ghost"));

    assert_eq!(
        graph
            .add_node("n1", "x", "y", None, None)
            .unwrap_err()
            .message(),
        "Node with id \"n1\" already exists"
    );
    assert_eq!(
        graph
            .add_edge("missing", "n1", "r", 1.0)
            .unwrap_err()
            .message(),
        "Source node \"missing\" does not exist"
    );
    assert_eq!(
        graph
            .add_edge("n1", "missing", "r", 1.0)
            .unwrap_err()
            .message(),
        "Target node \"missing\" does not exist"
    );
    assert_eq!(
        graph.close_thread("nope", "s", None).unwrap_err().message(),
        "Thread \"nope\" not found"
    );
    assert_eq!(
        graph.recall_thread("nope", None).unwrap_err().message(),
        "Thread \"nope\" not found in memory or archive"
    );
    assert_eq!(
        graph.inspect_node("nope", None).unwrap_err().message(),
        "Node \"nope\" not found in memory or archive"
    );
    assert_eq!(
        graph.export_subthread("nope").unwrap_err().message(),
        "Thread \"nope\" not found"
    );

    // Empty summary string falls back in the card.
    let card = graph.close_thread("t1", "", None).unwrap();
    assert_eq!(card, "[Thread:t1 (ARCHIVED)] Title -> No summary recorded.");
    assert_eq!(graph.active_thread_id, None);
}

#[test]
fn archive_rejected_isolates_and_recall_inspect_restore() {
    let fixture = fixture();
    let input = &fixture["input"];
    let rejected = input["rejected_subthread"].clone();
    let rejected_map = rejected.as_object().unwrap().clone();
    let reason = input["reject_reason"].as_str().unwrap();
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".gkh").join("archive.db");
    let db_str = db_path.to_string_lossy().into_owned();

    let mut graph = ContextGraph::new(input["session_id"].as_str().unwrap());
    graph.open_thread("t-main", "Main", None);
    graph
        .add_node("m1", "action", "main node", None, None)
        .unwrap();

    graph
        .archive_rejected_subthread(&rejected_map, reason, Some(&db_str))
        .unwrap();
    assert!(!graph.threads.contains_key("t-rejected"));
    assert!(!graph.nodes.contains_key("r1"));
    assert!(graph.nodes.contains_key("m1"));
    assert!(db_path.exists());

    let conn = Connection::open(&db_path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT thread_id, status, summary FROM threads_archive WHERE thread_id = 't-rejected'",
        )
        .unwrap();
    assert_eq!(stmt.step().unwrap(), Step::Row);
    assert_eq!(stmt.column_text(0).as_deref(), Some("t-rejected"));
    assert_eq!(stmt.column_text(1).as_deref(), Some("REJECTED"));
    assert_eq!(
        stmt.column_text(2).as_deref(),
        Some("REJECTED: touched protected verification file")
    );
    stmt.finalize().unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM thread_nodes_archive WHERE node_id = 'r1'")
        .unwrap();
    assert_eq!(stmt.step().unwrap(), Step::Row);
    assert_eq!(stmt.column_text(0).as_deref(), Some("{\"exit_code\": 1}"));
    stmt.finalize().unwrap();

    let recalled = graph.recall_thread("t-rejected", Some(&db_str)).unwrap();
    assert_eq!(recalled.status, ThreadStatus::Rejected);
    assert_eq!(recalled.title, "Rejected alternative");
    assert_eq!(recalled.invariants, vec!["No silent edits".to_string()]);
    assert_eq!(recalled.node_ids, vec!["r1".to_string()]);
    assert_eq!(
        recalled.summary.as_deref(),
        Some("REJECTED: touched protected verification file")
    );
    assert!(recalled.created_at.starts_with("20") && recalled.created_at.ends_with("+00:00"));
    assert!(recalled.closed_at.as_deref().unwrap().ends_with("+00:00"));
    assert_eq!(
        graph.nodes.get("r1").unwrap().created_at,
        "2026-01-01T00:00:00+00:00"
    );
    assert!(graph.threads.contains_key("t-rejected"));
    assert!(graph.nodes.contains_key("r1"));

    let inspected = Value::Object(graph.inspect_node("r1", Some(&db_str)).unwrap());
    assert_eq!(
        inspected,
        json!({
            "node_id": "r1",
            "kind": "action",
            "label": "Edit tests directly",
            "payload": {"exit_code": 1},
            "thread_id": "t-rejected",
            "created_at": "2026-01-01T00:00:00+00:00"
        })
    );
    let keys: Vec<&str> = inspected
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "node_id",
            "kind",
            "label",
            "payload",
            "thread_id",
            "created_at"
        ]
    );

    let exported = Value::Object(graph.export_subthread("t-rejected").unwrap());
    assert_eq!(exported["status"], json!("REJECTED"));
    assert_eq!(exported["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(exported["edges"], json!([]));

    // No archive path: rejected subthread leaves no in-memory or disk state.
    let mut plain = ContextGraph::new("s");
    let other_path = tmp.path().join("never.db");
    plain
        .archive_rejected_subthread(&rejected_map, "reason", None)
        .unwrap();
    plain
        .archive_rejected_subthread(
            &rejected_map,
            "reason",
            Some(other_path.to_string_lossy().as_ref()),
        )
        .unwrap();
    assert!(!plain.threads.contains_key("t-rejected"));
    assert!(!plain.nodes.contains_key("r1"));
    assert!(other_path.exists());
}

#[test]
fn export_no_archive_file_and_missing_table_recall() {
    let tmp = TempDir::new().unwrap();
    let empty_db = tmp.path().join("empty.db");
    Connection::open(&empty_db).unwrap();
    let empty_db_str = empty_db.to_string_lossy().into_owned();
    let mut graph = ContextGraph::new("s");
    let err = graph.recall_thread("t", Some(&empty_db_str)).unwrap_err();
    assert_eq!(err.message(), "Thread \"t\" not found in memory or archive");
    let err = graph
        .recall_thread(
            "t",
            Some(tmp.path().join("absent.db").to_string_lossy().as_ref()),
        )
        .unwrap_err();
    assert_eq!(err.message(), "Thread \"t\" not found in memory or archive");
    let _ = fs::metadata(&empty_db).unwrap();
    let err = graph.inspect_node("n", Some(&empty_db_str));
    // Missing archive table is a real SQLite error, not a silent success.
    assert!(err.is_err());
}

#[test]
fn merge_subthread_cross_links_and_export_filtering() {
    let mut graph = ContextGraph::new("s");
    graph.set_root_invariants(vec!["inv1".to_string()]);
    graph.open_thread("t-parent", "Parent", None);
    graph
        .add_node("p1", "decision", "parent lead", None, None)
        .unwrap();
    graph.open_thread("t-child", "Child", Some(vec!["child inv".to_string()]));
    let mut c1_payload = Map::new();
    c1_payload.insert("k".to_string(), json!(1));
    graph
        .add_node("c1", "action", "child lead", Some(c1_payload), None)
        .unwrap();
    let mut c2_payload = Map::new();
    c2_payload.insert("exit_code".to_string(), json!(0));
    graph
        .add_node("c2", "receipt", "child check", Some(c2_payload), None)
        .unwrap();
    graph.add_edge("c1", "c2", "verifies", 2.0).unwrap();

    let merged_data: Value = serde_json::from_str(
        r#"{
            "thread_id": "t-merged",
            "title": "Merged sub",
            "status": "BOGUS",
            "invariants": ["merged inv"],
            "node_ids": ["m1", "m2"],
            "nodes": [
                {"node_id": "m1", "kind": "action", "label": "first", "payload": {"a": 1}, "created_at": "2026-01-01T00:00:00+00:00"},
                {"node_id": "m2", "kind": "action", "label": "second", "payload": {}, "created_at": "2026-01-01T00:00:00+00:00"}
            ],
            "edges": [
                {"from_node": "m1", "to_node": "m2", "relation": "subtask_of", "weight": 1.0},
                {"from_node": "m1", "to_node": "missing", "relation": "ignored", "weight": 1.0}
            ],
            "summary": "merged summary",
            "created_at": "2026-01-02T03:04:05+00:00",
            "closed_at": "2026-01-02T03:04:06+00:00"
        }"#,
    )
    .unwrap();
    let merged = graph
        .merge_subthread(merged_data.as_object().unwrap(), Some("t-parent"))
        .unwrap();
    assert_eq!(merged.status, ThreadStatus::Resolved);
    assert_eq!(merged.title, "Merged sub");
    assert_eq!(merged.node_ids, vec!["m1", "m2"]);
    assert_eq!(merged.summary.as_deref(), Some("merged summary"));
    assert_eq!(
        graph.threads.get("t-merged").unwrap().status,
        ThreadStatus::Resolved
    );
    assert_eq!(
        graph.threads.get("t-parent").unwrap().node_ids,
        vec!["p1".to_string()]
    );
    // Merged edge m1->m2 appended, missing endpoint skipped, cross link m2->p1 appended.
    let edge_values: Vec<Value> = graph.edges.iter().map(|e| e.to_value()).collect();
    assert_eq!(edge_values.len(), 3);
    assert_eq!(edge_values[0]["from_node"], json!("c1"));
    assert_eq!(edge_values[1]["from_node"], json!("m1"));
    assert_eq!(edge_values[1]["to_node"], json!("m2"));
    assert_eq!(
        edge_values[2],
        json!({
            "from_node": "m2",
            "to_node": "p1",
            "relation": "subtask_of",
            "weight": 1.0
        })
    );

    // Export includes only edges with both endpoints in the thread's node_ids.
    let exported = Value::Object(graph.export_subthread("t-merged").unwrap());
    let export_keys: Vec<&str> = exported
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        export_keys,
        vec![
            "thread_id",
            "title",
            "status",
            "invariants",
            "node_ids",
            "summary",
            "created_at",
            "closed_at",
            "nodes",
            "edges"
        ]
    );
    assert_eq!(exported["status"], json!("RESOLVED"));
    assert_eq!(exported["edges"].as_array().unwrap().len(), 1);
    assert_eq!(exported["edges"][0]["from_node"], json!("m1"));
    assert_eq!(exported["nodes"][0]["thread_id"], json!("t-merged"));
    assert_eq!(exported["nodes"][0]["payload"], json!({"a": 1}));

    // Compile while active thread is still t-child: resolved merged shows as card.
    let compiled = graph.compile_context(4096);
    assert!(compiled.contains("Active Thread: Child (t-child)"));
    assert!(compiled.contains("  [Thread:t-merged (RESOLVED)] Merged sub -> merged summary"));
    assert!(compiled.contains("• [action:c1] child lead"));
    assert!(compiled.contains("• [receipt:c2] child check"));
    assert!(!compiled.contains("• [decision:p1] parent lead"));

    // Default title/created_at/status and active parent fallback; node overwrite.
    let mut data = Map::new();
    data.insert("thread_id".to_string(), json!("t-default"));
    data.insert("node_ids".to_string(), json!(["m1"]));
    data.insert(
        "nodes".to_string(),
        json!([{"node_id": "m1", "label": "overwritten"}]),
    );
    graph.open_thread("t-active-parent", "Active Parent", None);
    graph
        .add_node("ap1", "action", "active lead", None, None)
        .unwrap();
    let merged_default = graph.merge_subthread(&data, None).unwrap();
    assert_eq!(merged_default.title, "Subthread t-default");
    assert_eq!(merged_default.status, ThreadStatus::Resolved);
    assert!(merged_default.invariants.is_empty());
    assert!(merged_default.summary.is_none());
    assert!(merged_default.closed_at.is_none());
    let overwritten = graph.nodes.get("m1").unwrap();
    assert_eq!(overwritten.kind, "action");
    assert_eq!(overwritten.label, "overwritten");
    assert_eq!(overwritten.thread_id.as_deref(), Some("t-default"));
    assert_eq!(
        graph.edges.last().unwrap(),
        &gkh_core_rs::context_graph::ContextEdge::new("m1", "ap1", "subtask_of", 1.0)
    );

    // Node order overwrite keeps original insertion position for existing ids.
    let mut overwrite_data = Map::new();
    overwrite_data.insert("thread_id".to_string(), json!("t-overwrite"));
    overwrite_data.insert("node_ids".to_string(), json!(["c1"]));
    overwrite_data.insert(
        "nodes".to_string(),
        json!([{"node_id": "c1", "kind": "decision", "label": "changed"}]),
    );
    graph
        .merge_subthread(&overwrite_data, Some("t-parent"))
        .unwrap();
    let node_ids_order: Vec<&String> = graph.nodes.keys().iter().collect();
    assert_eq!(node_ids_order[0].as_str(), "p1");
    assert_eq!(node_ids_order[1].as_str(), "c1");
    assert_eq!(graph.nodes.get("c1").unwrap().label, "changed");
}
