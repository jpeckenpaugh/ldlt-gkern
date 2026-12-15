//! Integration tests for audit_deliverables: repo/diff scan, banned markers,
//! Rust extra patterns, git changed receipts, test re-execution branches,
//! claims, verdict precedence, and validation errors. Deterministic fixtures
//! only (stub uv/cargo scripts in isolated <TMP>/bin; no network/LLM).

mod common;

use common::{keys, TestEnv};
use gkh_core_rs::audit::py_repr_value;
use gkh_core_rs::kernel::Kernel;
use gkh_core_rs::receipts::spawn_command;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn run_git(env: &TestEnv, args: &[&str]) {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(&env.ws)
        .env_clear()
        .envs(&env.env)
        .env("GIT_AUTHOR_NAME", "GKH Parity")
        .env("GIT_AUTHOR_EMAIL", "parity@example.invalid")
        .env("GIT_COMMITTER_NAME", "GKH Parity")
        .env("GIT_COMMITTER_EMAIL", "parity@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = spawn_command(&mut cmd)
        .expect("spawn git")
        .wait_with_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn audit_repo_scope_banned_hits_and_inconclusive_no_build() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write(
        "app.py",
        "import os\n# TODO: remove temporary hack\nplaceholder_value = 1\n",
    );
    let mut kernel = env.kernel();
    let resp = kernel.audit_deliverables(".", None, 1200, "repo").unwrap();
    assert_eq!(resp.verb, "audit_deliverables");
    assert_eq!(
        keys(&resp.payload),
        vec![
            "path",
            "verdict",
            "verdict_tiers",
            "checks",
            "failures",
            "env_scrubbed",
            "note"
        ]
    );
    assert_eq!(
        resp.payload["path"],
        Value::from(env.ws.to_string_lossy().as_ref())
    );
    assert_eq!(resp.payload["verdict"], Value::from("FAIL"));
    let checks = resp.payload["checks"].as_object().unwrap();
    assert_eq!(
        checks.keys().cloned().collect::<Vec<_>>(),
        vec!["banned_scan", "test_reexecution"]
    );
    let scan = &checks["banned_scan"];
    assert_eq!(scan["status"], Value::from("FAIL"));
    assert_eq!(scan["language"], Value::from("python"));
    assert_eq!(scan["files_scanned"], Value::from(1));
    assert_eq!(
        scan["hits"],
        json!([
            {"file":"app.py","line":2,"pattern":"TODO","text":"# TODO: remove temporary hack"},
            {"file":"app.py","line":2,"pattern":"temporary","text":"# TODO: remove temporary hack"},
            {"file":"app.py","line":3,"pattern":"placeholder","text":"placeholder_value = 1"}
        ])
    );
    assert_eq!(
        scan["policy_source"],
        Value::from("AGENTS.md pre-commit scan (verbatim pattern set)")
    );
    let test_check = &checks["test_reexecution"];
    assert_eq!(test_check["status"], Value::from("INCONCLUSIVE"));
    assert_eq!(test_check["env_scrubbed"], Value::Bool(true));
    assert_eq!(
        test_check["note"],
        Value::from(format!(
            "no Cargo.toml or pyproject.toml in {}; no recognized build system \u{2014} tests were NOT re-executed. No success is claimed.",
            env.ws.to_string_lossy()
        ))
    );
    assert_eq!(
        resp.payload["failures"],
        json!([
            "banned pattern 'TODO' at app.py:2",
            "banned pattern 'temporary' at app.py:2",
            "banned pattern 'placeholder' at app.py:3"
        ])
    );
    assert_eq!(resp.payload["env_scrubbed"], Value::Bool(true));
    assert_eq!(
        resp.payload["verdict_tiers"],
        Value::from("PASS / FAIL / INCONCLUSIVE \u{2014} no other tiers exist")
    );
    // Non-git diff fallback records the git rev-parse check receipt.
    let diff_resp = kernel.audit_deliverables(".", None, 1200, "diff").unwrap();
    assert_eq!(diff_resp.payload["verdict"], Value::from("FAIL"));
    assert_eq!(diff_resp.receipts().len(), 1);
    assert_eq!(
        diff_resp.receipts()[0].argv,
        vec!["git", "rev-parse", "--is-inside-work-tree"]
    );
    assert_ne!(diff_resp.receipts()[0].sha256, "");
}

#[test]
fn audit_rust_patterns_and_exemptions() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write(
        "src/lib.rs",
        "#[allow(dead_code)]\n#[allow(dead_code, reason = \"test\")]\nfn a() -> bool {\n    return true;\n}\n#[cfg(test)]\nfn t() -> bool { return false; }\n// TODO placeholder\n",
    );
    let mut kernel = env.kernel();
    let resp = kernel.audit_deliverables(".", None, 2000, "repo").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["language"], Value::from("rust"));
    assert_eq!(scan["files_scanned"], Value::from(1));
    let hits = scan["hits"].as_array().unwrap();
    assert_eq!(
        hits,
        &vec![
            json!({"file":"src/lib.rs","line":1,"pattern":"#[allow( without reason =","text":"#[allow(dead_code)]"}),
            json!({"file":"src/lib.rs","line":4,"pattern":"hardcoded stub return","text":"return true;"}),
            // #[cfg(test)] is a line-level exclusion only; the stub return on
            // the next line is still reported (oracle AGENTS.md grep -v semantics).
            json!({"file":"src/lib.rs","line":7,"pattern":"hardcoded stub return","text":"fn t() -> bool { return false; }"}),
            json!({"file":"src/lib.rs","line":8,"pattern":"TODO","text":"// TODO placeholder"}),
            json!({"file":"src/lib.rs","line":8,"pattern":"placeholder","text":"// TODO placeholder"}),
        ]
    );
    assert_eq!(resp.payload["verdict"], Value::from("FAIL"));
}

#[test]
fn audit_pyproject_stub_uv_env_scrub_and_claims() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write(
        "pyproject.toml",
        "[project]\nname = \"demo\"\nversion = \"0.0.0\"\n",
    );
    env.write("app.py", "def add(a, b):\n    return a + b\n");
    env.write(
        "tests/test_app.py",
        "from app import add\nassert add(1, 2) == 3\n",
    );
    env.write_exec(
        &env.bin,
        "uv",
        "#!/bin/sh\nprintf 'audit=%s llm=%s\\n' \"${GKH_IN_AUDIT-unset}\" \"${GKH_LLM_MODEL-unset}\"\nprintf '1 passed\\n'\nexit 0\n",
    );
    let mut session_env = env.env.clone();
    session_env.insert("GKH_LLM_MODEL".to_string(), "secret-model".to_string());
    session_env.insert("GKH_LLM_KEY".to_string(), "secret-key".to_string());
    let mut kernel = env.kernel_with_env(session_env);

    let claims = json!([
        {"command":"printf gkh-claim-ok","expected_substring":"gkh-claim-ok"},
        {"command":"printf actual","expected_substring":"missing"}
    ]);
    let resp = kernel
        .audit_deliverables(".", Some(&claims), 1200, "repo")
        .unwrap();
    assert_eq!(resp.payload["verdict"], Value::from("FAIL"));
    let checks = &resp.payload["checks"];
    assert_eq!(
        keys(checks),
        vec!["banned_scan", "test_reexecution", "claims"]
    );
    let scan = &checks["banned_scan"];
    assert_eq!(scan["status"], Value::from("PASS"));
    assert_eq!(scan["files_scanned"], Value::from(2));
    assert_eq!(scan["hits"], json!([]));
    let test_check = &checks["test_reexecution"];
    assert_eq!(test_check["status"], Value::from("PASS"));
    assert_eq!(
        test_check["argv"],
        json!(["uv", "run", "pytest", "tests/", "-q"])
    );
    assert_eq!(test_check["returncode"], Value::from(0));
    assert_eq!(test_check["timed_out"], Value::Bool(false));
    assert_eq!(test_check["env_scrubbed"], Value::Bool(true));
    assert_eq!(test_check["result_line"], Value::from("1 passed"));
    assert_eq!(
        test_check["stdout_tail"],
        Value::from("audit=1 llm=unset\n1 passed\n")
    );
    assert_eq!(test_check["stderr_tail"], Value::from(""));
    assert_eq!(test_check["output_truncated"], Value::Bool(false));
    assert_eq!(
        test_check["raw_output"],
        Value::from("full output in provenance.commands")
    );
    let claims_check = &checks["claims"];
    assert_eq!(claims_check["status"], Value::from("FAIL"));
    let results = claims_check["results"].as_array().unwrap();
    assert_eq!(results[0]["status"], Value::from("PASS"));
    assert_eq!(results[0]["stdout_tail"], Value::from("gkh-claim-ok"));
    assert_eq!(results[1]["status"], Value::from("FAIL"));
    assert_eq!(results[1]["stdout_tail"], Value::from("actual"));
    assert_eq!(
        results[1]["note"],
        Value::from(
            "expected substring not found in the re-executed output; the actual output is recorded here and in provenance.commands."
        )
    );
    assert_eq!(
        resp.payload["failures"],
        json!(["claim failed: 'printf actual' did not produce 'missing'"])
    );
    assert_eq!(resp.receipts().len(), 3);
    assert_eq!(
        resp.receipts()[0].argv,
        vec!["uv", "run", "pytest", "tests/", "-q"]
    );
    assert_eq!(
        resp.receipts()[1].argv,
        vec!["sh", "-c", "printf gkh-claim-ok"]
    );
    assert_eq!(resp.receipts()[2].argv, vec!["sh", "-c", "printf actual"]);
    assert!(resp.receipts().iter().all(|r| !r.sha256.is_empty()));
}

#[test]
fn audit_pyproject_failed_tests_and_failure_string() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("pyproject.toml", "[project]\nname = \"demo\"\n");
    env.write("app.py", "x = 1\n");
    env.write_exec(
        &env.bin,
        "uv",
        "#!/bin/sh\nprintf 'FAIL: test_a\\n'\nprintf '1 failed\\n'\nexit 1\n",
    );
    let mut kernel = env.kernel();
    let claims = json!([{"command":"printf ok","expected_substring":"ok"}]);
    let resp = kernel
        .audit_deliverables(".", Some(&claims), 1200, "repo")
        .unwrap();
    let test_check = &resp.payload["checks"]["test_reexecution"];
    assert_eq!(test_check["status"], Value::from("FAIL"));
    assert_eq!(test_check["returncode"], Value::from(1));
    assert_eq!(test_check["result_line"], Value::from("1 failed"));
    assert_eq!(
        test_check["stdout_tail"],
        Value::from("FAIL: test_a\n1 failed\n")
    );
    assert_eq!(
        resp.payload["failures"],
        json!(["uv run pytest tests/ -q failed (rc=1): 1 failed"])
    );
    assert_eq!(resp.payload["verdict"], Value::from("FAIL"));
    assert_eq!(resp.receipts().len(), 2);
}

#[test]
fn audit_pytest_missing_and_nested_and_no_sources() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    // no source -> language none/INCONCLUSIVE, claims omitted
    let mut kernel = env.kernel();
    let resp = kernel.audit_deliverables(".", None, 1200, "repo").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["status"], Value::from("INCONCLUSIVE"));
    assert_eq!(scan["language"], Value::from("none"));
    assert_eq!(scan["files_scanned"], Value::from(0));
    assert_eq!(
        scan["note"],
        Value::from(
            "no Rust (src/**/*.rs) or Python (**/*.py) source files found; the banned-pattern scan covered nothing."
        )
    );
    assert!(scan.get("policy_source").is_none());
    assert_eq!(resp.payload["verdict"], Value::from("INCONCLUSIVE"));
    assert!(resp.receipts().is_empty());

    // pyproject with uv reporting Failed to spawn -> INCONCLUSIVE pytest note
    env.write("pyproject.toml", "[project]\nname = \"demo\"\n");
    env.write("clean.py", "x = 1\n");
    env.write_exec(
        &env.bin,
        "uv",
        "#!/bin/sh\nprintf 'Failed to spawn pytest\\n' >&2\nexit 1\n",
    );
    let mut kernel = env.kernel();
    let resp = kernel.audit_deliverables(".", None, 1200, "repo").unwrap();
    let test_check = &resp.payload["checks"]["test_reexecution"];
    assert_eq!(test_check["status"], Value::from("INCONCLUSIVE"));
    assert_eq!(
        test_check["note"],
        Value::from(
            "pytest not installed in project environment \u{2014} tests were NOT re-executed"
        )
    );
    assert!(test_check.get("result_line").is_none());
    assert_eq!(resp.payload["verdict"], Value::from("INCONCLUSIVE"));

    // Nested audit flag set in kernel env -> skipped branch
    let mut nested_env = env.env.clone();
    nested_env.insert("GKH_IN_AUDIT".to_string(), "1".to_string());
    let mut nested_kernel = env.kernel_with_env(nested_env);
    let nested = nested_kernel
        .audit_deliverables(".", None, 1200, "repo")
        .unwrap();
    assert_eq!(
        nested.payload["checks"]["test_reexecution"],
        json!({
            "status":"INCONCLUSIVE",
            "note":"nested audit invocation skipped to prevent recursion",
            "env_scrubbed":true
        })
    );
    assert!(nested.receipts().is_empty());
}

#[test]
fn audit_cargo_branch_uses_stub_and_result_line() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("Cargo.toml", "[package]\nname = \"demo\"\n");
    env.write(
        "src/lib.rs",
        "pub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n",
    );
    env.write_exec(
        &env.bin,
        "cargo",
        "#!/bin/sh\nprintf 'running 1 test\\n'\nprintf 'test result: ok. 1 passed; 0 failed; 0 ignored\\n'\nexit 0\n",
    );
    let mut kernel = env.kernel();
    let resp = kernel.audit_deliverables(".", None, 1200, "repo").unwrap();
    let test_check = &resp.payload["checks"]["test_reexecution"];
    assert_eq!(test_check["status"], Value::from("PASS"));
    assert_eq!(test_check["argv"], json!(["cargo", "test", "--lib"]));
    assert_eq!(
        test_check["result_line"],
        Value::from("test result: ok. 1 passed; 0 failed; 0 ignored")
    );
    assert_eq!(resp.payload["verdict"], Value::from("PASS"));
    assert_eq!(resp.payload["failures"], json!([]));
    assert_eq!(resp.receipts().len(), 1);
    assert_eq!(resp.receipts()[0].argv, vec!["cargo", "test", "--lib"]);
}

#[test]
fn audit_diff_scope_git_changed_files() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("committed_clean.py", "clean = 1\n");
    env.write("committed_dirty.py", "# FIXME already committed\n");
    run_git(&env, &["init", "-b", "main"]);
    run_git(&env, &["add", "-A"]);
    run_git(&env, &["commit", "-m", "initial"]);
    env.write("clean_new.py", "new_value = 2\n");

    let mut kernel = env.kernel();
    // Untracked clean new file only -> committed dirty file skipped by diff scope.
    let resp = kernel.audit_deliverables(".", None, 1200, "diff").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["status"], Value::from("PASS"));
    assert_eq!(scan["files_scanned"], Value::from(1));
    assert_eq!(scan["hits"], json!([]));
    assert_eq!(resp.payload["verdict"], Value::from("INCONCLUSIVE"));
    assert_eq!(resp.receipts().len(), 3);
    assert_eq!(
        resp.receipts()[0].argv,
        vec!["git", "rev-parse", "--is-inside-work-tree"]
    );
    assert_eq!(
        resp.receipts()[1].argv,
        vec!["git", "diff", "--name-only", "HEAD"]
    );
    assert_eq!(
        resp.receipts()[2].argv,
        vec!["git", "ls-files", "--others", "--exclude-standard"]
    );

    // Modify committed file and add TODO marker.
    env.write("committed_clean.py", "clean = 1\n# TODO fix\n");
    let resp = kernel.audit_deliverables(".", None, 1200, "diff").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["status"], Value::from("FAIL"));
    assert_eq!(scan["files_scanned"], Value::from(2));
    assert_eq!(
        scan["hits"],
        json!([{"file":"committed_clean.py","line":2,"pattern":"TODO","text":"# TODO fix"}])
    );

    // Restore committed file content -> only untracked clean_new.py remains.
    env.write("committed_clean.py", "clean = 1\n");
    let resp = kernel.audit_deliverables(".", None, 1200, "diff").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["status"], Value::from("PASS"));
    assert_eq!(scan["files_scanned"], Value::from(1));
    // Remove untracked file -> empty diff -> early PASS note with 0 files.
    fs::remove_file(env.ws.join("clean_new.py")).unwrap();
    let resp = kernel.audit_deliverables(".", None, 1200, "diff").unwrap();
    let scan = &resp.payload["checks"]["banned_scan"];
    assert_eq!(scan["status"], Value::from("PASS"));
    assert_eq!(scan["files_scanned"], Value::from(0));
    assert_eq!(
        scan["note"],
        Value::from("no changed files \u{2014} nothing to scan")
    );
    assert_eq!(
        scan["policy_source"],
        Value::from("AGENTS.md pre-commit scan (verbatim pattern set)")
    );
}

#[test]
fn audit_validation_errors_and_python_repr() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("clean.py", "x = 1\n");
    env.write("not_a_dir.txt", "plain\n");
    let mut kernel = env.kernel();

    let err = kernel
        .audit_deliverables(".", None, 1200, "bogus")
        .unwrap_err();
    assert_eq!(err.error_type_name(), "KernelError");
    assert_eq!(
        err.message(),
        "invalid scan_scope: 'bogus'; must be 'diff' or 'repo'"
    );
    let err = kernel
        .audit_deliverables("not_a_dir.txt", None, 1200, "diff")
        .unwrap_err();
    assert_eq!(
        err.message(),
        format!(
            "audit target is not a directory: {}",
            env.ws.join("not_a_dir.txt").to_string_lossy()
        )
    );
    let bad_claims = json!([{"command": 1, "expected_substring": "x"}]);
    let err = kernel
        .audit_deliverables(".", Some(&bad_claims), 1200, "repo")
        .unwrap_err();
    assert_eq!(
        err.message(),
        "claims[0] must be a dict with string keys 'command' and 'expected_substring'; got {'command': 1, 'expected_substring': 'x'}"
    );
    let bad2 = json!([{"command": "x"}]);
    let err = kernel
        .audit_deliverables(".", Some(&bad2), 1200, "repo")
        .unwrap_err();
    assert_eq!(
        err.message(),
        "claims[0] must be a dict with string keys 'command' and 'expected_substring'; got {'command': 'x'}"
    );
    assert_eq!(
        py_repr_value(&json!({"a":[true,null,1.0,"é"]})),
        "{'a': [True, None, 1.0, 'é']}"
    );
}

#[test]
fn audit_propagates_missing_cargo_as_inconclusive() {
    let _test_lock = common::test_lock();
    let env = TestEnv::new();
    env.write("Cargo.toml", "[package]\nname = \"demo\"\n");
    env.write("src/lib.rs", "pub fn x() {}\n");
    // Hide host cargo by preparing a minimal PATH containing only an empty bin dir.
    let empty_bin = env.root.join("emptybin");
    fs::create_dir_all(&empty_bin).unwrap();
    let minimal_path = format!(
        "{}:{}",
        env.bin.to_string_lossy(),
        empty_bin.to_string_lossy()
    );
    let mut session_env = env.env.clone();
    session_env.insert("PATH".to_string(), minimal_path);
    let mut kernel = env.kernel_with_env(session_env);
    // Make sure cargo isn't reachable through fallback system dirs by using a clean PATH.
    let resp = kernel.audit_deliverables(".", None, 1200, "repo").unwrap();
    let test_check = &resp.payload["checks"]["test_reexecution"];
    if test_check["status"] == "INCONCLUSIVE" {
        assert!(test_check["note"]
            .as_str()
            .unwrap()
            .starts_with("cannot re-execute tests: required CLI not found on PATH: 'cargo'"));
        assert_eq!(test_check["env_scrubbed"], Value::Bool(true));
    } else {
        // Host cargo still found if shell path lookup reached /usr/bin via wrapper; not possible with this PATH.
        panic!("unexpected test status: {test_check}");
    }
    let _ = Path::new("unused");
    let _: Option<Kernel> = None;
}
