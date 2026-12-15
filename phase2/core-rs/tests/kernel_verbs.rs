//! Integration tests for kernel verbs, cache/saturation, containment,
//! search/exec/process-group timeout, env isolation, plugin wrappers, and
//! ledger wrappers. Real filesystem/process execution only; no mocks.

mod common;

use common::{keys, TestEnv};
use gkh_core_rs::kernel::VERB_NAMES;
use gkh_core_rs::receipts::spawn_command;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

#[test]
fn status_contract_and_verb_names_order() {
    let _test_lock = common::test_lock();
    assert_eq!(VERB_NAMES.len(), 65);
    assert_eq!(VERB_NAMES[0], "read");
    assert_eq!(VERB_NAMES[24], "rerun");
    assert_eq!(VERB_NAMES[64], "ci");
    let env = TestEnv::new();
    let kernel = env.kernel();
    let resp = kernel.status(5000);
    assert_eq!(resp.verb, "status");
    assert!(resp.receipts().is_empty());
    assert!(!resp.truncated);
    assert_eq!(
        keys(&resp.payload),
        vec![
            "project",
            "cwd",
            "git_head",
            "database",
            "atheneum_database",
            "verbs_available",
            "plugins"
        ]
    );
    assert_eq!(resp.payload["project"], Value::from("ws"));
    assert_eq!(
        resp.payload["cwd"],
        Value::from(env.ws.to_string_lossy().as_ref())
    );
    assert_eq!(resp.payload["git_head"], Value::Null);
    assert_eq!(resp.payload["database"], Value::Null);
    assert_eq!(
        resp.payload["atheneum_database"],
        Value::from(env.atheneum.to_string_lossy().as_ref())
    );
    let verbs = resp.payload["verbs_available"].as_array().unwrap();
    assert_eq!(verbs.len(), 65);
    let plugins = resp.payload["plugins"].as_object().unwrap();
    assert_eq!(plugins.len(), 13);
    assert!(plugins["atheneum"]
        .as_str()
        .unwrap()
        .starts_with("atheneum \u{2014} atheneum memory graph"));
    assert_eq!(
        resp.provenance.dbs.get("atheneum").and_then(Value::as_str),
        Some(env.atheneum.to_string_lossy().as_ref())
    );
    // list_plugins never touches the sidecar
    let kernel = env.kernel();
    let listed = kernel.list_plugins(5000);
    assert!(!kernel.plugins.bridge_is_spawned());
    assert_eq!(keys(&listed.payload), vec!["plugins", "count"]);
    assert_eq!(listed.payload["count"], Value::from(13));
    assert_eq!(listed.payload["plugins"], resp.payload["plugins"]);
}

#[test]
fn read_write_patch_edit_success_receipts_and_aliases() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("a.txt", "alpha\nbeta\ngamma\n");
    let mut kernel = env.kernel();

    let written = kernel.write("new.txt", "one\ntwo", true, 400);
    assert_eq!(written.payload["path"], Value::from("new.txt"));
    assert_eq!(written.payload["written"], Value::Bool(true));
    assert_eq!(written.payload["bytes"], Value::from(7));
    assert_eq!(written.payload["lines"], Value::from(2));
    assert_eq!(written.receipts().len(), 1);
    let receipt = &written.receipts()[0];
    assert_eq!(
        receipt.argv,
        vec![
            "write".to_string(),
            "new.txt".to_string(),
            "--bytes=7".to_string(),
            "--lines=2".to_string()
        ]
    );
    assert_eq!(receipt.stdout, "wrote 7 bytes (2 lines) to new.txt");
    assert_eq!(receipt.duration_ms, 1);
    assert!(receipt.sha256.is_empty());
    assert!(receipt.prev_sha256.is_empty());

    let read = kernel.read("a.txt", None, None, None, None, 1200).unwrap();
    assert_eq!(read.receipts().len(), 1);
    assert_eq!(
        read.receipts()[0].argv,
        vec!["read", "a.txt", "--lines=1-3"]
    );
    assert_eq!(
        read.payload["content"],
        Value::from("1: alpha\n2: beta\n3: gamma")
    );
    assert_eq!(read.payload["start_line"], Value::from(1));
    assert_eq!(read.payload["end_line"], Value::from(3));
    assert_eq!(read.payload["total_lines"], Value::from(3));
    assert_eq!(
        keys(&read.payload),
        vec![
            "path",
            "found",
            "available",
            "refusal",
            "start_line",
            "end_line",
            "total_lines",
            "content"
        ]
    );

    let selective = kernel
        .read("a.txt", Some(2), Some(2), None, None, 200)
        .unwrap();
    assert_eq!(selective.payload["content"], Value::from("2: beta"));
    assert_eq!(
        selective.receipts()[0].stdout,
        "read 1 lines (2-2) from a.txt"
    );

    let patched = kernel.patch("a.txt", "beta", "BETA", 400);
    assert_eq!(
        patched.payload,
        serde_json::json!({"path":"a.txt","patched":true,"occurrences_found":1})
    );
    assert_eq!(
        patched.receipts()[0].stdout,
        "patched 1 occurrence in a.txt"
    );
    assert_eq!(
        fs::read_to_string(env.ws.join("a.txt")).unwrap(),
        "alpha\nBETA\ngamma\n"
    );

    let edited = kernel.edit("a.txt", "BETA\ngamma", "BETA\nDELTA", "", "", 400);
    assert_eq!(edited.payload["patched"], Value::Bool(true));
    assert_eq!(edited.receipts()[0].stdout, "edited 1 occurrence in a.txt");
    assert_eq!(
        fs::read_to_string(env.ws.join("a.txt")).unwrap(),
        "alpha\nBETA\nDELTA\n"
    );

    // aliases start_line/end_line and conflict errors
    let alias_read = kernel
        .read("a.txt", None, None, Some(2), Some(2), 400)
        .unwrap();
    assert_eq!(alias_read.payload["content"], Value::from("2: BETA"));
    let err = kernel
        .read("a.txt", Some(1), None, Some(1), None, 400)
        .unwrap_err();
    assert_eq!(err.error_type_name(), "TypeError");
    assert_eq!(
        err.message(),
        "k.read() got both 'start' and 'start_line' \u{2014} pass only one"
    );
    let err = kernel
        .read("a.txt", None, Some(2), None, Some(2), 400)
        .unwrap_err();
    assert_eq!(
        err.message(),
        "k.read() got both 'end' and 'end_line' \u{2014} pass only one"
    );
}

#[test]
fn read_hot_cache_saturation_and_exemptions() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("a.txt", "alpha\nbeta\ngamma\n");
    let big: String = (1..=120).map(|i| format!("line-{i}\n")).collect();
    env.write("big.txt", &big);
    env.write("spec.md", "spec\n");
    env.write("conductor/tracks/t1/spec.md", "track spec\n");
    let mut kernel = env.kernel();

    let first = kernel
        .read("a.txt", Some(1), Some(2), None, None, 400)
        .unwrap();
    assert_eq!(first.receipts().len(), 1);
    assert!(!first.payload.as_object().unwrap().contains_key("cached"));
    let second = kernel
        .read("a.txt", Some(1), Some(2), None, None, 400)
        .unwrap();
    assert!(second.receipts().is_empty());
    assert_eq!(second.payload["cached"], Value::Bool(true));
    assert_eq!(second.payload["content"], first.payload["content"]);
    assert_eq!(
        keys(&second.payload).last().map(String::as_str),
        Some("cached")
    );

    kernel.write("a.txt", "new1\nnew2\n", true, 400);
    let fresh = kernel
        .read("a.txt", Some(1), Some(2), None, None, 400)
        .unwrap();
    assert_eq!(fresh.receipts().len(), 1);
    assert!(!fresh.payload.as_object().unwrap().contains_key("cached"));
    assert_eq!(fresh.payload["content"], Value::from("1: new1\n2: new2"));

    // Big span saturates on the third read in the same 50-line bucket.
    for expected_count in 1..=4 {
        let resp = kernel
            .read("big.txt", Some(1), Some(100), None, None, 400)
            .unwrap();
        if expected_count < 3 {
            assert_eq!(resp.payload["found"], Value::Bool(true));
        } else {
            assert!(resp.receipts().is_empty());
            assert_eq!(
                resp.payload["warning"],
                Value::from("HARNESS_READ_SATURATION_LIMIT")
            );
            assert_eq!(resp.payload["available"], Value::Bool(false));
            assert_eq!(resp.payload["refusal"], Value::Bool(true));
            assert_eq!(resp.payload["read_count"], Value::from(expected_count));
            assert_eq!(resp.payload["first_read_turn"], Value::from(1));
            assert_eq!(resp.payload["path"], Value::from("big.txt"));
            assert_eq!(resp.payload["lines"], serde_json::json!([1, 100]));
            let excerpt = resp.payload["excerpt_head"].as_str().unwrap();
            assert_eq!(excerpt.chars().count(), 400);
            assert!(excerpt.starts_with("line-1\nline-2"));
            assert!(resp.payload["reason"]
                .as_str()
                .unwrap()
                .contains("already read"));
            assert!(resp.payload["guidance"]
                .as_str()
                .unwrap()
                .contains("k.patch('big.txt'"));
        }
    }
    // Quantized bucket shares count with a different span in 1..100.
    let shared = kernel
        .read("big.txt", Some(10), Some(90), None, None, 400)
        .unwrap();
    assert_eq!(
        shared.payload["warning"],
        Value::from("HARNESS_READ_SATURATION_LIMIT")
    );
    assert_eq!(shared.payload["read_count"], Value::from(5));
    // Different bucket is not saturated.
    let other_bucket = kernel
        .read("big.txt", Some(151), Some(160), None, None, 400)
        .unwrap();
    assert_eq!(other_bucket.payload["found"], Value::Bool(true));

    // Exempt spec files never saturate.
    for _ in 0..4 {
        let r = kernel.read("spec.md", None, None, None, None, 400).unwrap();
        assert_eq!(r.payload["found"], Value::Bool(true));
        let r2 = kernel
            .read("conductor/tracks/t1/spec.md", None, None, None, None, 400)
            .unwrap();
        assert_eq!(r2.payload["found"], Value::Bool(true));
    }

    // Missing file saturates too, with empty excerpt at the third read.
    for count in 1..=3 {
        let resp = kernel
            .read("does-not-exist.txt", None, None, None, None, 400)
            .unwrap();
        if count < 3 {
            assert_eq!(resp.payload["found"], Value::Bool(false));
            assert_eq!(
                resp.payload["error"],
                Value::from("file not found: does-not-exist.txt")
            );
            assert!(!resp.payload.as_object().unwrap().contains_key("available"));
        } else {
            assert_eq!(
                resp.payload["warning"],
                Value::from("HARNESS_READ_SATURATION_LIMIT")
            );
            assert_eq!(resp.payload["excerpt_head"], Value::from(""));
            assert_eq!(resp.payload["read_count"], Value::from(3));
        }
    }
}

#[test]
fn read_hot_cache_lru_max_eight() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    for i in 0..9 {
        env.write(&format!("f{i}.txt"), &format!("value-{i}\n"));
    }
    let mut kernel = env.kernel();
    for i in 0..9 {
        let r = kernel
            .read(&format!("f{i}.txt"), None, None, None, None, 400)
            .unwrap();
        assert_eq!(r.receipts().len(), 1);
    }
    // Oldest (f0) was evicted; f1 and f8 remain cached.
    let r1 = kernel.read("f1.txt", None, None, None, None, 400).unwrap();
    assert!(r1.receipts().is_empty());
    assert_eq!(r1.payload["cached"], Value::Bool(true));
    let r8 = kernel.read("f8.txt", None, None, None, None, 400).unwrap();
    assert!(r8.receipts().is_empty());
    let r0 = kernel.read("f0.txt", None, None, None, None, 400).unwrap();
    assert_eq!(r0.receipts().len(), 1);
}

#[test]
fn write_patch_edit_containment_and_errors() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("keep.txt", "line1\nline2\nline3\n");
    fs::write(env.root.join("outside.txt"), "outside\n").unwrap();
    symlink("../outside.txt", env.ws.join("escape")).unwrap();
    symlink("keep.txt", env.ws.join("inside_link")).unwrap();
    let mut kernel = env.kernel();

    let refused = kernel.write("../outside.txt", "pwn", true, 400);
    assert_eq!(refused.payload["written"], Value::Bool(false));
    assert_eq!(refused.provenance.commands.len(), 0);
    let msg = refused.payload["error"].as_str().unwrap();
    assert!(msg.starts_with("refused: '../outside.txt' resolves outside the workspace ("));
    assert!(msg.ends_with("). write() only creates/modifies files inside the current workspace."));
    assert_eq!(
        fs::read_to_string(env.root.join("outside.txt")).unwrap(),
        "outside\n"
    );

    let refused = kernel.write("escape", "pwn", true, 400);
    assert_eq!(refused.payload["written"], Value::Bool(false));
    assert_eq!(
        fs::read_to_string(env.root.join("outside.txt")).unwrap(),
        "outside\n"
    );

    let allowed = kernel.write("inside_link", "new\n", true, 400);
    assert_eq!(allowed.payload["written"], Value::Bool(true));
    assert_eq!(
        fs::read_to_string(env.ws.join("keep.txt")).unwrap(),
        "new\n"
    );
    assert!(env
        .ws
        .join("escape")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());

    let no_overwrite = kernel.write("keep.txt", "nope", false, 400);
    assert_eq!(
        no_overwrite.payload["error"],
        Value::from("file exists and overwrite=False: keep.txt")
    );
    let created = kernel.write("sub/dir/new.txt", "x", true, 400);
    assert_eq!(created.payload["written"], Value::Bool(true));
    assert_eq!(
        fs::read_to_string(env.ws.join("sub/dir/new.txt")).unwrap(),
        "x"
    );

    let placeholder = kernel.patch("FILE", "a", "b", 400);
    assert!(placeholder.payload["error"]
        .as_str()
        .unwrap()
        .starts_with("[HARNESS INTERVENTION] 'FILE' is a placeholder variable name."));
    let placeholder = kernel.patch("<path>", "a", "b", 400);
    assert!(placeholder.payload["error"]
        .as_str()
        .unwrap()
        .contains("placeholder variable name"));
    let empty = kernel.patch("keep.txt", "   ", "x", 400);
    assert_eq!(
        empty.payload["error"],
        Value::from(
            "refused: target is empty. patch() replaces an exact, non-empty substring - it cannot mean 'prepend' or 'append'. To add content at the top of a file, k.read() it first and use its first real line as the target with your addition included in replacement, or use k.write() to rewrite the whole file."
        )
    );
    let not_found = kernel.patch("keep.txt", "nope", "x", 400);
    assert_eq!(
        not_found.payload["error"],
        Value::from("target string not found in keep.txt.")
    );
    env.write("keep.txt", "line1\nline2\nline3\n");
    let hinted = kernel.patch("keep.txt", "line2\nmissing", "x", 400);
    assert_eq!(
        hinted.payload["error"],
        Value::from("target string not found in keep.txt. Did you mean near line 2: line2?")
    );
    let missing = kernel.patch("missing.txt", "a", "b", 400);
    assert_eq!(
        missing.payload["error"],
        Value::from("file not found: missing.txt")
    );
    let escape_patch = kernel.patch("escape", "outside", "x", 400);
    assert!(escape_patch.payload["error"]
        .as_str()
        .unwrap()
        .starts_with("refused: 'escape' resolves outside the workspace ("));
    assert!(escape_patch.payload["error"]
        .as_str()
        .unwrap()
        .ends_with("). patch() only modifies files inside the current workspace."));
    assert_eq!(
        fs::read_to_string(env.root.join("outside.txt")).unwrap(),
        "outside\n"
    );

    let empty_edit = kernel.edit("keep.txt", "   ", "x", "", "", 400);
    assert_eq!(
        empty_edit.payload["error"],
        Value::from("refused: search string is empty. edit() requires non-empty search text.")
    );
    let missing_edit = kernel.edit("missing.txt", "x", "y", "", "", 400);
    assert_eq!(
        missing_edit.payload["error"],
        Value::from("file not found: missing.txt")
    );
    let escape_edit = kernel.edit("escape", "x", "y", "", "", 400);
    assert_eq!(
        escape_edit.payload["error"],
        Value::from("file not found: escape")
    );
}

#[test]
fn patch_edit_fuzzy_hints_aliases_and_occurrences() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    let content = "def alpha():\n    return 1\n\ndef beta():\n    x = 2\n    return x\n";
    env.write("f.py", content);
    let mut kernel = env.kernel();

    let edited = kernel.edit(
        "f.py",
        "def beta():\n  x = 2\n  return x",
        "def beta():\n    x = 3\n    return x",
        "",
        "",
        400,
    );
    assert_eq!(edited.payload["patched"], Value::Bool(true));
    let updated = fs::read_to_string(env.ws.join("f.py")).unwrap();
    assert_eq!(
        updated,
        "def alpha():\n    return 1\n\ndef beta():\n    x = 3\n    return x\n"
    );

    // The blank line's stripped text ("") is a substring of first_line, so the
    // fuzzy hint lands on line 3 exactly like the oracle predicate.
    let hint = kernel.edit("f.py", "    return 99", "bytes", "", "", 400);
    assert_eq!(
        hint.payload["error"],
        Value::from(
            "target string not found in f.py. Found near line 3: . Use k.read('f.py') to inspect lines."
        )
    );

    // target/replacement aliases fallback.
    let alias = kernel.edit("f.py", "", "", "x = 3", "x = 4", 400);
    assert_eq!(alias.payload["patched"], Value::Bool(true));
    assert!(fs::read_to_string(env.ws.join("f.py"))
        .unwrap()
        .contains("x = 4"));

    // patch counts occurrences but replaces only the first.
    env.write("dup.py", "    return x\n    return x\n");
    let patched = kernel.patch("dup.py", "    return x", "    return y", 400);
    assert_eq!(patched.payload["occurrences_found"], Value::from(2));
    assert_eq!(
        fs::read_to_string(env.ws.join("dup.py")).unwrap(),
        "    return y\n    return x\n"
    );
    let hint = kernel.patch("dup.py", "    return x\nmissing", "z", 400);
    assert_eq!(
        hint.payload["error"],
        Value::from("target string not found in dup.py. Did you mean near line 2: return x?")
    );
}

#[test]
fn exec_string_array_nonzero_tail_timeout_and_env_isolation() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    let mut kernel = env.kernel();

    let resp = kernel.exec(&Value::from("printf hi"), 30, 400).unwrap();
    assert_eq!(
        resp.payload,
        serde_json::json!({
            "command":"printf hi","returncode":0,"timed_out":false,"stdout":"hi","stderr":""
        })
    );
    assert_eq!(
        resp.receipts()[0].argv,
        vec![
            "bash".to_string(),
            "-c".to_string(),
            "printf hi".to_string()
        ]
    );
    assert!(!resp.receipts()[0].sha256.is_empty());

    let resp = kernel
        .exec(&serde_json::json!(["printf", "%s", "a b"]), 30, 400)
        .unwrap();
    assert_eq!(resp.payload["command"], Value::from("printf %s a b"));
    assert_eq!(resp.payload["stdout"], Value::from("a b"));
    assert_eq!(resp.receipts()[0].argv, vec!["printf", "%s", "a b"]);

    let resp = kernel
        .exec(&Value::from("printf out; printf err >&2; exit 3"), 30, 400)
        .unwrap();
    assert_eq!(resp.payload["returncode"], Value::from(3));
    assert_eq!(resp.payload["stdout"], Value::from("out"));
    assert_eq!(resp.payload["stderr"], Value::from("err"));
    assert!(resp.ok());

    let resp = kernel
        .exec(&Value::from("printf '%02050d' 0"), 30, 4000)
        .unwrap();
    let stdout = resp.payload["stdout"].as_str().unwrap();
    assert_eq!(stdout.len(), 2050 - 50 + "[...50 chars elided...]\n".len());
    assert!(stdout.starts_with("[...50 chars elided...]\n"));

    // env isolation: HOME resolves to isolated temp home, not host HOME.
    let resp = kernel
        .exec(
            &Value::from("printf %s \"$HOME|$TMPDIR|$GIT_CONFIG_NOSYSTEM\""),
            30,
            800,
        )
        .unwrap();
    assert_eq!(
        resp.payload["stdout"].as_str().unwrap(),
        format!(
            "{}|{}|1",
            env.home.to_string_lossy(),
            env.tmp.to_string_lossy()
        )
    );

    // missing executable error
    let err = kernel
        .exec(&serde_json::json!(["gkh-no-such-exec"]), 30, 400)
        .unwrap_err();
    assert_eq!(err.error_type_name(), "KernelError");
    assert!(err
        .message()
        .starts_with("required CLI not found on PATH: 'gkh-no-such-exec' ("));

    // budget truncation on tiny budget with a long string payload
    let resp = kernel
        .exec(&Value::from("printf '%0200d' 0"), 30, 5)
        .unwrap();
    assert!(resp.truncated);
    assert_eq!(resp.payload["truncated"], Value::Bool(true));
    assert!(resp.payload["truncation_note"].is_string());
    assert!(resp.payload["stdout"].as_str().unwrap().len() < 200);
}

#[test]
fn exec_timeout_kills_process_group() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    let mut kernel = env.kernel();
    let started = std::time::Instant::now();
    let resp = kernel
        .exec(&Value::from("sleep 30 & echo $! > child.pid; wait"), 1, 400)
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(resp.payload["returncode"], Value::from(-1));
    assert_eq!(resp.payload["timed_out"], Value::Bool(true));
    assert_eq!(resp.payload["stdout"], Value::from(""));
    assert_eq!(
        resp.payload["stderr"],
        Value::from("\n[grounded-kernel] TIMEOUT after 1s; output above is partial.")
    );
    assert!(resp.receipts()[0].timed_out);
    let pid: i32 = fs::read_to_string(env.ws.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Give the kernel a moment to reap and verify the process group member is gone.
    let mut alive = true;
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(50));
        let mut kill_cmd = Command::new("sh");
        kill_cmd.arg("-c").arg(format!("kill -0 {pid} 2>/dev/null"));
        let status = spawn_command(&mut kill_cmd).unwrap().wait().unwrap();
        if !status.success() {
            alive = false;
            break;
        }
    }
    assert!(!alive, "background child {pid} survived process-group kill");
}

#[test]
fn search_args_hits_excludes_guidance_and_saturation() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("src/hit.py", "ALPHA = 1\nneedle_here = 'ALPHA'\n");
    env.write("src/other.py", "nothing = 2\n");
    env.write("tests/test_hit.py", "needle_here\n");
    env.write("ignored.txt", "needle_here\n");
    env.write("doc.md", "needle_here doc\n");
    let mut kernel = env.kernel();

    let resp = kernel.search("needle_here", ".", false, 0, 1000).unwrap();
    assert_eq!(resp.payload["found"], Value::Bool(true));
    let matches: Vec<String> = resp.payload["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(matches.iter().any(|m| m.contains("src/hit.py:2:")));
    assert!(matches.iter().any(|m| m.contains("doc.md:1:")));
    assert!(!matches.iter().any(|m| m.contains("tests/")));
    assert!(!matches.iter().any(|m| m.contains("ignored.txt")));
    let argv = &resp.receipts()[0].argv;
    assert_eq!(argv[0], "grep");
    assert!(argv.contains(&"--exclude-dir=tests".to_string()));
    // check ordering near the end: -m 50 -- pattern path
    assert_eq!(argv[argv.len() - 5], "-m");
    assert_eq!(argv[argv.len() - 4], "50");
    assert_eq!(argv[argv.len() - 3], "--");
    assert_eq!(argv[argv.len() - 2], "needle_here");
    assert_eq!(argv[argv.len() - 1], ".");
    assert!(!argv.contains(&"-C".to_string()));

    let tests_search = kernel
        .search("needle_here", "tests", false, 0, 1000)
        .unwrap();
    assert_eq!(tests_search.payload["found"], Value::Bool(true));
    assert!(!tests_search.receipts()[0]
        .argv
        .contains(&"--exclude-dir=tests".to_string()));

    let with_tests = kernel.search("needle_here", ".", true, 0, 1000).unwrap();
    let matches = with_tests.payload["matches"].as_array().unwrap();
    assert!(matches
        .iter()
        .any(|m| m.as_str().unwrap().contains("tests/test_hit.py")));

    // Third exact pattern::path is saturated.
    let sat = kernel.search("needle_here", ".", false, 0, 1000).unwrap();
    assert_eq!(
        sat.payload["warning"],
        Value::from("HARNESS_SEARCH_SATURATION_LIMIT")
    );
    assert_eq!(sat.payload["pattern"], Value::from("needle_here"));
    assert_eq!(sat.payload["path"], Value::from("."));
    assert_eq!(sat.payload["inspections"], Value::from(3));
    assert!(sat.payload.get("found").is_none());
    assert!(sat.receipts().is_empty());
    assert!(sat.payload["guidance"]
        .as_str()
        .unwrap()
        .contains("You have searched pattern 'needle_here' 3 times"));

    let missing = kernel
        .search("no_such_symbol_xyz", ".", false, 0, 1000)
        .unwrap();
    assert_eq!(
        missing.payload,
        serde_json::json!({
            "pattern":"no_such_symbol_xyz",
            "found":false,
            "match_count":0,
            "matches":[],
            "guidance":"no matches in the repo. If the question asks about this feature, the honest answer is UNKNOWN."
        })
    );
    assert_eq!(missing.receipts()[0].returncode, 1);

    let ctx = kernel.search("ALPHA", "src", false, 1, 1000).unwrap();
    let argv = &ctx.receipts()[0].argv;
    let c_idx = argv.iter().position(|a| a == "-C").unwrap();
    assert_eq!(argv[c_idx + 1], "1");
    assert!(ctx.payload["match_count"].as_i64().unwrap() >= 1);

    let regex = kernel
        .search("needle_here = 'ALPHA'", "src", false, 0, 1000)
        .unwrap();
    assert_eq!(regex.payload["found"], Value::Bool(true));
}

#[test]
fn context_wrappers_and_ledger_wrappers() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    let mut kernel = env.kernel();
    let opened = kernel.open_thread("t1", "Kernel wrapper thread", Some(vec!["i1".into()]), 400);
    assert_eq!(opened.verb, "open_thread");
    assert_eq!(
        opened.payload,
        serde_json::json!({
            "thread_id":"t1","title":"Kernel wrapper thread","status":"OPEN","invariants":["i1"]
        })
    );
    assert!(opened.receipts().is_empty());
    kernel
        .context_graph
        .add_node(
            "n1",
            "receipt",
            "audit",
            Some(
                serde_json::json!({"exit_code":0})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            None,
        )
        .unwrap();
    let compiled = kernel.compile_context(4096, 400);
    assert_eq!(compiled.verb, "compile_context");
    assert_eq!(compiled.payload["active_thread"], Value::from("t1"));
    assert_eq!(
        compiled.payload["estimated_tokens"],
        Value::from(
            compiled.payload["compiled_context"]
                .as_str()
                .unwrap()
                .chars()
                .count() as i64
                / 4
        )
    );
    let closed = kernel.close_thread("t1", "done", None, 400).unwrap();
    let expected_db = env.ws.join(".gkh").join("archive.db");
    assert_eq!(
        closed.payload["archived_to"],
        Value::from(expected_db.to_string_lossy().as_ref())
    );
    assert_eq!(
        closed.payload["summary_card"],
        Value::from("[Thread:t1 (ARCHIVED)] Kernel wrapper thread -> done")
    );
    assert!(expected_db.is_file());
    let recalled = kernel.recall_thread("t1", None, 400);
    assert_eq!(recalled.payload["available"], Value::Bool(true));
    assert_eq!(recalled.payload["status"], Value::from("ARCHIVED"));
    assert_eq!(recalled.payload["node_count"], Value::from(1));
    let unknown = kernel.recall_thread("nope", None, 400);
    assert_eq!(unknown.payload["available"], Value::Bool(false));
    assert_eq!(
        unknown.payload["reason"],
        Value::from("Thread \"nope\" not found in memory or archive")
    );
    let inspected = kernel.inspect_node("n1", None, 400).unwrap();
    assert_eq!(inspected.payload["node_id"], Value::from("n1"));
    let inspect_err = kernel.inspect_node("nope", None, 400).unwrap_err();
    assert_eq!(inspect_err.error_type_name(), "ValueError");
    assert_eq!(
        inspect_err.message(),
        "Node \"nope\" not found in memory or archive"
    );

    // Ledger local-first append/verify with absent atheneum DB.
    let appended = kernel
        .ledger_append(
            "sess",
            "claim",
            None,
            serde_json::json!({"msg":"hello"}),
            &[],
            400,
        )
        .unwrap();
    assert_eq!(appended.verb, "ledger_append");
    assert_eq!(
        appended.payload,
        serde_json::json!({
            "available":false,
            "reason":format!("no atheneum DB at {}; ledger is unavailable.", env.atheneum.to_string_lossy())
        })
    );
    assert!(env.ws.join(".gkh/ledger/sess.jsonl").is_file());
    let verified = kernel.ledger_verify("sess", 400).unwrap();
    assert_eq!(verified.payload["verdict"], Value::from("PASS"));
    assert_eq!(verified.payload["entries"], Value::from(1));
    let tampered = kernel.patch(".gkh/ledger/sess.jsonl", "\"hello\"", "\"tampered\"", 400);
    assert_eq!(tampered.payload["patched"], Value::Bool(true));
    let failed = kernel.ledger_verify("sess", 400).unwrap();
    assert_eq!(failed.payload["verdict"], Value::from("FAIL"));
    assert_eq!(
        failed.payload["reason"],
        Value::from("hash mismatch at index 0 (seq 0): tampered data")
    );
    assert!(failed.ok());
}

#[test]
fn plugin_manifest_wrapper_loads_real_gitops_and_shuts_down() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    // git fixture so plugin sidecar can run git status
    let git_env = env.env.clone();
    for argv in [
        vec!["git", "init", "-b", "main"],
        vec!["git", "add", "-A"],
        vec!["git", "commit", "--allow-empty", "-m", "initial"],
    ] {
        let mut cmd = Command::new(argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&env.ws)
            .env_clear()
            .envs(&git_env)
            .env("GIT_AUTHOR_NAME", "GKH Parity")
            .env("GIT_AUTHOR_EMAIL", "parity@example.invalid")
            .env("GIT_COMMITTER_NAME", "GKH Parity")
            .env("GIT_COMMITTER_EMAIL", "parity@example.invalid")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = spawn_command(&mut cmd).unwrap().wait_with_output().unwrap();
        assert!(out.status.success(), "git fixture failed: {:?}", out);
    }
    let mut kernel = env.kernel();
    let manifest = kernel.plugin_manifest("gitops").unwrap();
    assert_eq!(manifest["name"], Value::from("gitops"));
    assert_eq!(manifest["loaded"], Value::Bool(true));
    assert_eq!(manifest["quarantined"], Value::Bool(false));
    assert_eq!(
        manifest["repr"],
        Value::from("<PluginHandle gitops (loaded)>")
    );
    let resp = kernel
        .plugin_invoke("gitops", "git_status", None, 400)
        .unwrap();
    assert_eq!(resp.verb, "gitops.git_status");
    assert_eq!(resp.payload["available"], Value::Bool(true));
    assert_eq!(resp.provenance.commands.len(), 1);
    assert_eq!(
        resp.provenance.commands[0].argv,
        vec!["git", "status", "--porcelain", "-b"]
    );
    let err = kernel.plugin_manifest("no_such_plugin").unwrap_err();
    assert_eq!(err.error_type_name(), "UnknownVerbError");
    assert_eq!(
        err.message(),
        "Unknown plugin 'no_such_plugin'. Registered plugins: atheneum, ci, context_manage, envoy, gitops, llmgrep, magellan, memoria, mirage, repomap, scaffold, splice, web"
    );
    kernel.shutdown();
    assert!(kernel.plugins.sidecar_pid().is_none());
}
