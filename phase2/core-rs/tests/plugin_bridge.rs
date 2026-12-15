//! End-to-end tests for the Rust plugin bridge, embedded registry, broker
//! policy, quarantine mapping, and lifecycle. Real plugin behavior tests spawn
//! the real `phase2/bridge/plugin_host.py` sidecar against the real
//! `grounded-kernel` plugin modules; the Python fault peer under
//! `tests/plugin_bridge_fault_host.py` is used only for protocol failure
//! injection and custom `host.exec` callback policy probes.

use gkh_core_rs::bridge::{Bridge, BridgeConfig, SessionContext};
use gkh_core_rs::error::KernelError;
use gkh_core_rs::plugins::{
    build_quarantine_response, quarantine_payload, registered_plugin_names, registry_entry,
    PluginManager, REGISTRY,
};
use gkh_core_rs::receipts::CommandReceipt;
use gkh_core_rs::responses::Response;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct TestSession {
    _temp: TempDir,
    root: PathBuf,
    ws: PathBuf,
    home: PathBuf,
    session_id: String,
    project: String,
    env: HashMap<String, String>,
    git_author_env: Vec<(&'static str, &'static str)>,
    git_head: Option<String>,
}

impl TestSession {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let root = temp.path().canonicalize().expect("canonical temp root");
        let ws = root.join("ws");
        let home = root.join("home");
        let tmp = root.join("tmp");
        let bin = root.join("bin");
        for dir in [&ws, &home, &tmp, &bin] {
            fs::create_dir_all(dir).expect("create session dir");
        }

        let mut env: HashMap<String, String> = std::env::vars().collect();
        let scrub_prefixes = ["GKH_", "GIT_", "PYTHON", "ATHENEUM", "MAGALLAN"];
        env.retain(|key, _| {
            !scrub_prefixes.iter().any(|prefix| key.starts_with(prefix))
                && !matches!(key.as_str(), "VIRTUAL_ENV" | "CONDA_PREFIX" | "OLDPWD")
        });
        let inherited_path = env
            .get("PATH")
            .cloned()
            .unwrap_or_else(|| "/usr/bin:/bin".to_string());
        env.insert("HOME".to_string(), home.to_string_lossy().into_owned());
        env.insert("TMPDIR".to_string(), tmp.to_string_lossy().into_owned());
        env.insert(
            "PATH".to_string(),
            format!("{}:{inherited_path}", bin.to_string_lossy()),
        );
        env.insert(
            "GIT_CEILING_DIRECTORIES".to_string(),
            root.to_string_lossy().into_owned(),
        );
        env.insert("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string());
        env.insert("LC_ALL".to_string(), "C".to_string());
        env.insert("LANG".to_string(), "C".to_string());
        env.insert("TZ".to_string(), "UTC".to_string());
        env.insert("COLUMNS".to_string(), "80".to_string());
        env.insert("GKH_SESSION_ID".to_string(), "ws-session".to_string());
        env.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string());
        env.insert("PYTHONHASHSEED".to_string(), "0".to_string());

        Self {
            _temp: temp,
            root,
            ws,
            home,
            session_id: "ws-session".to_string(),
            project: "ws".to_string(),
            env,
            git_author_env: vec![
                ("GIT_AUTHOR_NAME", "Test User"),
                ("GIT_AUTHOR_EMAIL", "test@example.com"),
                ("GIT_COMMITTER_NAME", "Test User"),
                ("GIT_COMMITTER_EMAIL", "test@example.com"),
                ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00"),
                ("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00"),
            ],
            git_head: None,
        }
    }

    fn session(&self) -> SessionContext {
        SessionContext::new(
            self.ws.to_string_lossy().into_owned(),
            self.root
                .join("missing_atheneum.db")
                .to_string_lossy()
                .into_owned(),
            self.git_head.clone(),
            self.session_id.clone(),
            self.project.clone(),
        )
    }

    fn write_file(&self, rel: &str, content: &str) -> PathBuf {
        let target = self.ws.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&target, content).expect("write fixture file");
        target
    }

    fn run_cmd(&self, argv: &[&str], cwd: &Path, extra_env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(argv[0]);
        command
            .args(&argv[1..])
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::null());
        for (key, value) in &self.env {
            command.env(key, value);
        }
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("run fixture command")
    }

    fn run_git(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut argv = vec!["git"];
        argv.extend_from_slice(args);
        self.run_cmd(&argv, &self.ws, extra_env)
    }

    fn init_git_repo(&mut self, branch: &str, message: &str) {
        let author = self.git_author_env.clone();
        let mut init = self.run_git(&["init", "-b", branch], &author);
        if !init.status.success() {
            init = self.run_git(&["init"], &author);
            if init.status.success() {
                init = self.run_git(&["checkout", "-b", branch], &author);
            }
        }
        assert!(
            init.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let add = self.run_git(&["add", "-A"], &author);
        assert!(
            add.status.success(),
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );
        let commit = self.run_git(&["commit", "-m", message], &author);
        assert!(
            commit.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        self.git_head = Some(self.git_head_now().expect("git head after init"));
    }

    fn git_commit(&mut self, message: &str) {
        let author = self.git_author_env.clone();
        let add = self.run_git(&["add", "-A"], &author);
        assert!(add.status.success());
        let commit = self.run_git(&["commit", "-m", message], &author);
        assert!(commit.status.success());
        self.git_head = Some(self.git_head_now().expect("git head after commit"));
    }

    fn git_head_now(&self) -> Option<String> {
        let output = self.run_cmd(&["git", "rev-parse", "HEAD"], &self.ws, &[]);
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn stdout_of(
        argv: &[&str],
        cwd: &Path,
        extra_env: &[(&str, &str)],
        env: &HashMap<String, String>,
    ) -> String {
        let mut command = Command::new(argv[0]);
        command
            .args(&argv[1..])
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let output = command.output().expect("run expected command");
        assert!(
            output.status.success(),
            "expected command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

fn manager(session: &TestSession) -> PluginManager {
    PluginManager::new(session.session(), session.env.clone())
}

fn fault_host_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("plugin_bridge_fault_host.py")
}

fn manager_with_fault(session: &TestSession, mode: &str) -> PluginManager {
    let mut mgr = manager(session);
    {
        let cfg = mgr.config_mut();
        cfg.plugin_host = fault_host_path();
        cfg.environment
            .insert("GKH_TEST_BRIDGE_FAULT".to_string(), mode.to_string());
    }
    mgr
}

fn object_args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("args must be object")
}

fn process_exists(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn assert_sealed_receipt(receipt: &CommandReceipt) {
    assert_eq!(receipt.prev_sha256, "");
    assert!(!receipt.sha256.is_empty());
    assert!(receipt.is_seal_valid(), "receipt seal invalid: {receipt:?}");
    assert_eq!(receipt.recompute_hash(""), receipt.sha256);
    assert_eq!(receipt.stdin, "");
}

fn assert_quarantine_refusal(response: &Response, plugin: &str, verb: &str, expected_reason: &str) {
    assert_eq!(response.verb, format!("{plugin}.{verb}"));
    assert_eq!(response.budget, 300);
    assert!(!response.truncated);
    assert!(response.provenance.commands.is_empty());
    assert_eq!(
        response.payload,
        quarantine_payload(plugin, verb, expected_reason)
    );
    let obj = response
        .payload
        .as_object()
        .expect("quarantine payload object");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "plugin",
            "verb",
            "quarantined",
            "error",
            "original_failure",
            "guidance"
        ]
    );
    assert_eq!(obj["quarantined"], json!(true));
    assert_eq!(obj["original_failure"], json!(expected_reason));
    assert_eq!(
        obj["error"],
        json!(format!(
            "plugin '{plugin}' is quarantined; its results are not served. This is an honest refusal, not a plugin answer."
        ))
    );
}

#[test]
fn registry_listing_is_at_rest_and_matches_real_sidecar_registry() {
    let session = TestSession::new();
    let mgr = manager(&session);
    let listing = mgr.listing();
    let names: Vec<&str> = listing.keys().map(String::as_str).collect();
    let expected_names = vec![
        "atheneum",
        "ci",
        "context_manage",
        "envoy",
        "gitops",
        "llmgrep",
        "magellan",
        "memoria",
        "mirage",
        "repomap",
        "scaffold",
        "splice",
        "web",
    ];
    assert_eq!(names, expected_names);
    assert_eq!(listing.len(), 13);
    assert_eq!(
        listing["gitops"],
        json!("gitops — gitops receipted repository inspection and guarded mutations")
    );
    assert_eq!(
        listing["ci"],
        json!("ci — ci gate runner with compact digest and failure signatures")
    );
    let payload = mgr.list_plugins_payload();
    let payload_obj = payload.as_object().unwrap();
    let payload_keys: Vec<&str> = payload_obj.keys().map(String::as_str).collect();
    assert_eq!(payload_keys, vec!["plugins", "count"]);
    assert_eq!(payload_obj["count"], json!(13));
    assert_eq!(payload_obj["plugins"], Value::Object(listing.clone()));
    assert!(!mgr.bridge_is_spawned());
    assert!(mgr.sidecar_pid().is_none());

    // Flat verb ownership semantics match oracle PluginManager.
    assert_eq!(
        mgr.find_verb_owner("git_status"),
        Some("gitops".to_string())
    );
    assert_eq!(mgr.find_verb_owner("map_repo"), Some("repomap".to_string()));
    assert_eq!(mgr.find_verb_owner("search"), None);
    assert_eq!(mgr.find_verb_owner("nope"), None);
    let flat = mgr.all_verbs_excluding(&["map_repo"]);
    assert!(flat.contains_key("git_status"));
    assert!(!flat.contains_key("map_repo"));
    assert!(!flat.contains_key("search"));

    // Unknown plugin errors are exact and never spawn the sidecar.
    let expected_unknown = format!(
        "Unknown plugin 'ghost'. Registered plugins: {}",
        registered_plugin_names().join(", ")
    );
    let mut mgr = mgr;
    match mgr.plugin_manifest("ghost") {
        Err(KernelError::UnknownVerb(message)) => assert_eq!(message, expected_unknown),
        other => panic!("expected UnknownVerb for ghost manifest, got {other:?}"),
    }
    match mgr.plugin_invoke("ghost", "x", None, 400) {
        Err(KernelError::UnknownVerb(message)) => assert_eq!(message, expected_unknown),
        other => panic!("expected UnknownVerb for ghost invoke, got {other:?}"),
    }
    assert!(!mgr.bridge_is_spawned());
    assert!(mgr.sidecar_pid().is_none());

    // Discovery parity against the real sidecar registry (imports package
    // init only) for all 13 entries, using a separate bridge so the
    // at-rest manager above remains untouched.
    let mut bridge = Bridge::new(BridgeConfig::default_for(&session.ws, session.env.clone()));
    let result = bridge.list_plugins().expect("sidecar list_plugins");
    let result_obj = result.as_object().expect("list_plugins result object");
    let keys: Vec<&str> = result_obj.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["registry", "listing", "count"]);
    assert_eq!(result_obj["count"], json!(13));
    let sidecar_registry = result_obj["registry"].as_object().unwrap();
    let sidecar_listing = result_obj["listing"].as_object().unwrap();
    let registry_names: Vec<&str> = sidecar_registry.keys().map(String::as_str).collect();
    assert_eq!(registry_names, expected_names);
    let sidecar_listing_names: Vec<&str> = sidecar_listing.keys().map(String::as_str).collect();
    assert_eq!(sidecar_listing_names, expected_names);
    for name in &expected_names {
        let entry = registry_entry(name).expect("embedded entry");
        let sidecar_entry = sidecar_registry[*name].as_object().unwrap();
        let sidecar_keys: Vec<&str> = sidecar_entry.keys().map(String::as_str).collect();
        assert_eq!(sidecar_keys, vec!["module", "purpose", "verbs"]);
        assert_eq!(sidecar_entry["module"], json!(entry.module));
        assert_eq!(sidecar_entry["purpose"], json!(entry.purpose));
        assert_eq!(sidecar_entry["verbs"], entry.verbs_value());
        assert_eq!(
            sidecar_listing[*name],
            json!(format!("{} — {}", entry.name, entry.purpose))
        );
    }
    assert_eq!(
        Value::Object(sidecar_listing.clone()),
        Value::Object(listing)
    );
    let pid = bridge.sidecar_pid().expect("sidecar spawned");
    bridge.shutdown();
    assert!(bridge.sidecar_pid().is_none());
    assert!(!process_exists(pid));

    // Never-spawned manager shutdown must not spawn a sidecar.
    let mut idle = PluginManager::new(session.session(), session.env.clone());
    idle.shutdown();
    assert!(!idle.bridge_is_spawned());
}

#[test]
fn manifest_loads_real_modules_and_unknown_verb_errors_are_exact() {
    let session = TestSession::new();
    let mut mgr = manager(&session);
    let mut first_pid = None;
    for plugin in ["gitops", "repomap", "ci"] {
        let value = mgr.plugin_manifest(plugin).expect("manifest");
        let obj = value.as_object().expect("manifest object");
        let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "name",
                "registry_purpose",
                "registry_verbs",
                "manifest",
                "verbs",
                "loaded",
                "quarantined",
                "quarantine_reason",
                "repr"
            ]
        );
        let entry = registry_entry(plugin).unwrap();
        assert_eq!(obj["name"], json!(plugin));
        assert_eq!(obj["registry_purpose"], json!(entry.purpose));
        assert_eq!(obj["registry_verbs"], entry.verbs_value());
        let manifest = obj["manifest"].as_object().unwrap();
        let manifest_keys: Vec<&str> = manifest.keys().map(String::as_str).collect();
        assert_eq!(manifest_keys, vec!["name", "purpose"]);
        assert_eq!(manifest["name"], json!(plugin));
        assert_eq!(manifest["purpose"], json!(entry.purpose));
        assert_eq!(obj["verbs"], entry.verbs_value());
        let verb_keys: Vec<String> = obj["verbs"].as_object().unwrap().keys().cloned().collect();
        let expected_verb_keys: Vec<String> = entry
            .verbs
            .iter()
            .map(|(verb, _)| (*verb).to_string())
            .collect();
        assert_eq!(verb_keys, expected_verb_keys);
        assert_eq!(obj["loaded"], json!(true));
        assert_eq!(obj["quarantined"], json!(false));
        assert_eq!(obj["quarantine_reason"], Value::Null);
        assert_eq!(
            obj["repr"],
            json!(format!("<PluginHandle {plugin} (loaded)>"))
        );
        let pid = mgr.sidecar_pid().expect("sidecar pid");
        if let Some(first) = first_pid {
            assert_eq!(first, pid, "one persistent sidecar serves all plugins");
        } else {
            first_pid = Some(pid);
        }
    }

    // Unknown verb on a loaded plugin: exact oracle message, no quarantine.
    let entry = registry_entry("gitops").unwrap();
    let usage = entry
        .verbs
        .iter()
        .map(|(_, line)| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let expected = format!("Unknown verb 'nope' on plugin 'gitops'.\nValid plugin verbs:\n{usage}");
    match mgr.plugin_invoke("gitops", "nope", None, 400) {
        Err(KernelError::UnknownVerb(message)) => assert_eq!(message, expected),
        other => panic!("expected UnknownVerb for unknown verb, got {other:?}"),
    }
    let handle = mgr.handle("gitops").expect("gitops handle");
    assert!(handle.loaded);
    assert!(!handle.quarantined);
    // Handle remains usable after unknown verb.
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "."}))),
            400,
        )
        .expect("git_status after unknown verb");
    assert_eq!(response.verb, "gitops.git_status");
    let pid = mgr.sidecar_pid().expect("sidecar alive");
    mgr.shutdown();
    assert!(mgr.sidecar_pid().is_none());
    assert!(!process_exists(pid));
    assert_eq!(REGISTRY.len(), 13);
}

#[test]
fn gitops_invokes_real_repo_with_sealed_receipts_budget_and_provenance() {
    let mut session = TestSession::new();
    session.write_file("tracked.txt", "hello\n");
    let long_subject = format!("initial {}", "m".repeat(140));
    session.init_git_repo("main", &long_subject);
    session.write_file("tracked.txt", "hello\nworld\n");
    session.git_commit("second commit");
    session.write_file("tracked.txt", "hello\nworld\nagain\n");
    session.write_file("new.txt", "new\n");
    let head = session.git_head.clone().expect("git head");
    let ws = session.ws.to_string_lossy().into_owned();

    let expected_status = TestSession::stdout_of(
        &["git", "status", "--porcelain", "-b"],
        &session.ws,
        &[],
        &session.env,
    );
    let expected_diff = TestSession::stdout_of(&["git", "diff"], &session.ws, &[], &session.env);

    let mut mgr = manager(&session);
    let status = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "."}))),
            400,
        )
        .expect("git_status");
    assert_eq!(status.verb, "gitops.git_status");
    assert_eq!(status.budget, 400);
    assert!(!status.truncated);
    let obj = status.payload.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["available", "path", "status"]);
    assert_eq!(obj["available"], json!(true));
    assert_eq!(obj["path"], json!(ws));
    assert_eq!(obj["status"], json!(expected_status));
    assert_eq!(status.provenance.commands.len(), 1);
    let receipt = &status.provenance.commands[0];
    assert_eq!(receipt.argv, vec!["git", "status", "--porcelain", "-b"]);
    assert_eq!(receipt.cwd, ws);
    assert_eq!(receipt.returncode, 0);
    assert_eq!(receipt.stdout, expected_status);
    assert_eq!(receipt.stderr, "");
    assert!(!receipt.timed_out);
    assert_sealed_receipt(receipt);
    assert_eq!(status.provenance.git_head, Some(head.clone()));
    assert_eq!(status.provenance.dbs, session.session().dbs());
    assert!(!status.provenance.timestamp.is_empty());

    let diff = mgr
        .plugin_invoke(
            "gitops",
            "git_diff",
            Some(&object_args(json!({"path": ".", "staged": false}))),
            400,
        )
        .expect("git_diff");
    let payload = diff.payload.as_object().unwrap();
    let keys: Vec<&str> = payload.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["available", "path", "staged", "diff"]);
    assert_eq!(payload["available"], json!(true));
    assert_eq!(payload["path"], json!(ws));
    assert_eq!(payload["staged"], json!(false));
    assert_eq!(payload["diff"], json!(expected_diff));
    assert!(payload["diff"].as_str().unwrap().contains("+again"));
    assert_eq!(diff.provenance.commands[0].argv, vec!["git", "diff"]);
    assert_sealed_receipt(&diff.provenance.commands[0]);

    let add = session.run_git(&["add", "tracked.txt"], &[]);
    assert!(add.status.success());
    let expected_staged =
        TestSession::stdout_of(&["git", "diff", "--staged"], &session.ws, &[], &session.env);
    let staged = mgr
        .plugin_invoke(
            "gitops",
            "git_diff",
            Some(&object_args(json!({"path": ".", "staged": true}))),
            450,
        )
        .expect("staged diff");
    assert_eq!(staged.budget, 450);
    assert_eq!(staged.payload["staged"], json!(true));
    assert_eq!(staged.payload["diff"], json!(expected_staged));
    assert_eq!(
        staged.provenance.commands[0].argv,
        vec!["git", "diff", "--staged"]
    );
    assert_sealed_receipt(&staged.provenance.commands[0]);

    let expected_log = TestSession::stdout_of(
        &["git", "log", "-n2", "--oneline"],
        &session.ws,
        &[],
        &session.env,
    );
    let log = mgr
        .plugin_invoke(
            "gitops",
            "git_log",
            Some(&object_args(json!({"path": ".", "limit": 2}))),
            700,
        )
        .expect("git_log");
    assert_eq!(log.budget, 700);
    let payload = log.payload.as_object().unwrap();
    let keys: Vec<&str> = payload.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["available", "path", "limit", "log"]);
    assert_eq!(payload["limit"], json!(2));
    assert_eq!(payload["log"], json!(expected_log));
    assert_eq!(
        log.provenance.commands[0].argv,
        vec!["git", "log", "-n2", "--oneline"]
    );
    assert_sealed_receipt(&log.provenance.commands[0]);

    // Budget truncation runs in core make_response over plugin payload while
    // preserving sealed receipt provenance.
    let truncated = mgr
        .plugin_invoke(
            "gitops",
            "git_log",
            Some(&object_args(json!({"path": ".", "limit": 2}))),
            20,
        )
        .expect("truncated git_log");
    assert_eq!(truncated.budget, 20);
    assert!(truncated.truncated);
    assert!(truncated.payload["truncation_note"]
        .as_str()
        .unwrap()
        .starts_with("payload exceeded budget=20 tokens"));
    assert_eq!(truncated.provenance.commands.len(), 1);
    assert_sealed_receipt(&truncated.provenance.commands[0]);
    assert_eq!(truncated.provenance.git_head, Some(head));

    let pid = mgr.sidecar_pid().expect("sidecar pid");
    mgr.shutdown();
    assert!(!process_exists(pid));
}

#[test]
fn repomap_map_repo_scans_workspace_and_records_three_git_receipts() {
    let mut session = TestSession::new();
    session.write_file(
        "pyproject.toml",
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    session.write_file("main.py", "print('hi')\n");
    session.write_file("src/lib.py", "x = 1\n");
    session.write_file("tests/test_a.py", "assert True\n");
    session.write_file("ship.sh", "#!/bin/sh\necho hi\n");
    session.write_file(
        "conductor/tracks/t1/metadata.json",
        "{\"status\": \"READY\"}\n",
    );
    session.init_git_repo("main", "initial commit");
    let head = session.git_head.clone().expect("head");
    let ws = session.ws.to_string_lossy().into_owned();

    let mut mgr = manager(&session);
    let response = mgr
        .plugin_invoke(
            "repomap",
            "map_repo",
            Some(&object_args(json!({"path": "."}))),
            800,
        )
        .expect("map_repo");
    assert_eq!(response.verb, "repomap.map_repo");
    assert_eq!(response.budget, 800);
    let payload = response.payload.as_object().unwrap();
    let keys: Vec<&str> = payload.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "path",
            "exists",
            "languages",
            "manifests",
            "build_cmd",
            "test_cmd",
            "verify_cmd_suggested",
            "kernel_patterns_suggested",
            "src_dirs",
            "test_dirs",
            "entry_points",
            "code_index",
            "git",
            "conductor"
        ]
    );
    assert_eq!(payload["path"], json!(ws));
    assert_eq!(payload["exists"], json!(true));
    assert_eq!(
        payload["languages"],
        json!([{"lang": "Python", "share": 0.75}, {"lang": "Shell", "share": 0.25}])
    );
    assert_eq!(payload["manifests"], json!({"python": "pyproject.toml"}));
    assert_eq!(payload["build_cmd"], json!("pip install -e ."));
    assert_eq!(
        payload["test_cmd"],
        json!("python -m unittest discover -s tests")
    );
    assert_eq!(
        payload["verify_cmd_suggested"],
        json!("python -m unittest discover -s tests")
    );
    assert_eq!(payload["kernel_patterns_suggested"], Value::Null);
    assert_eq!(payload["src_dirs"], json!(["src"]));
    assert_eq!(payload["test_dirs"], json!(["tests"]));
    assert_eq!(payload["entry_points"], json!(["main.py"]));
    assert_eq!(
        payload["code_index"],
        json!({"magellan_db": null, "present": false})
    );
    assert_eq!(
        payload["git"],
        json!({"head": head, "branch": "main", "dirty": false})
    );
    assert_eq!(payload["conductor"], json!({"tracks": 1, "ready": 1}));

    let receipts = &response.provenance.commands;
    assert_eq!(receipts.len(), 3);
    let expected_args: [Vec<&str>; 3] = [
        vec!["git", "-C", ws.as_str(), "rev-parse", "HEAD"],
        vec![
            "git",
            "-C",
            ws.as_str(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
        ],
        vec!["git", "-C", ws.as_str(), "status", "--porcelain"],
    ];
    for (receipt, expected) in receipts.iter().zip(expected_args.iter()) {
        let got: Vec<&str> = receipt.argv.iter().map(String::as_str).collect();
        assert_eq!(&got, expected);
        assert_eq!(receipt.cwd, ws);
        assert_eq!(receipt.returncode, 0);
        assert_sealed_receipt(receipt);
    }

    // Non-existent path: honest unavailable payload with no receipts.
    let missing = mgr
        .plugin_invoke(
            "repomap",
            "map_repo",
            Some(&object_args(json!({"path": "nope"}))),
            800,
        )
        .expect("map_repo missing");
    let expected_path = format!("{ws}/nope");
    assert_eq!(
        missing.payload,
        json!({
            "path": expected_path,
            "exists": false,
            "available": false,
            "reason": format!("Path '{expected_path}' does not exist")
        })
    );
    assert!(missing.provenance.commands.is_empty());
    mgr.shutdown();
}

#[test]
fn ci_pass_and_fail_digest_logs_isolated_home_and_env() {
    let session = TestSession::new();
    let ws = session.ws.to_string_lossy().into_owned();
    let home = session.home.to_string_lossy().into_owned();
    let mut mgr = manager(&session);

    let pass_cmd = r#"printf 'Ran 3 tests in 0.042s\n\nOK\n'"#;
    let pass_result = mgr
        .plugin_invoke(
            "ci",
            "ci",
            Some(&object_args(json!({"verify_cmd": pass_cmd}))),
            600,
        )
        .expect("ci pass");
    assert_eq!(pass_result.verb, "ci.ci");
    assert_eq!(pass_result.budget, 600);
    let payload = pass_result.payload.as_object().unwrap();
    let keys: Vec<&str> = payload.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "available",
            "verdict",
            "path",
            "verify_cmd",
            "total_tests",
            "passed_tests",
            "failed_tests",
            "duration_s",
            "failure_signatures",
            "log_path"
        ]
    );
    assert_eq!(payload["available"], json!(true));
    assert_eq!(payload["verdict"], json!("pass"));
    assert_eq!(payload["path"], json!(ws));
    assert_eq!(payload["verify_cmd"], json!(pass_cmd));
    assert_eq!(payload["total_tests"], json!(3));
    assert_eq!(payload["passed_tests"], json!(3));
    assert_eq!(payload["failed_tests"], json!(0));
    let duration = payload["duration_s"].as_f64().unwrap();
    assert!((duration - 0.042).abs() < 1e-12);
    assert_eq!(payload["failure_signatures"], json!([]));
    let log_path = PathBuf::from(payload["log_path"].as_str().unwrap());
    assert_eq!(log_path.parent().unwrap(), session.home.join(".gkh/logs"));
    let log_name = log_path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(log_name.starts_with("ci_ws_"));
    assert!(log_name.ends_with(".log"));
    let log_text = fs::read_to_string(&log_path).expect("ci log readable");
    assert_eq!(
        log_text,
        format!(
            "CMD: {pass_cmd}\nRETURNCODE: 0\n--- STDOUT ---\nRan 3 tests in 0.042s\n\nOK\n\n--- STDERR ---\n\n"
        )
    );
    assert_eq!(pass_result.provenance.commands.len(), 1);
    let receipt = &pass_result.provenance.commands[0];
    assert_eq!(receipt.argv, vec!["bash", "-c", pass_cmd]);
    assert_eq!(receipt.cwd, ws);
    assert_eq!(receipt.returncode, 0);
    assert!(!receipt.timed_out);
    assert_sealed_receipt(receipt);

    session.write_file("failpkg/.keep", "");
    let fail_cmd = r#"printf 'FAIL: test_bad (tests.test_x.TestBad)\nAssertionError: boom\n\nRan 4 tests in 0.020s\n\nFAILED (failures=1)\n'; exit 1"#;
    let fail_result = mgr
        .plugin_invoke(
            "ci",
            "ci",
            Some(&object_args(
                json!({"path": "failpkg", "verify_cmd": fail_cmd}),
            )),
            600,
        )
        .expect("ci fail");
    let payload = fail_result.payload.as_object().unwrap();
    assert_eq!(payload["available"], json!(true));
    assert_eq!(payload["verdict"], json!("fail"));
    assert_eq!(payload["path"], json!(format!("{ws}/failpkg")));
    assert_eq!(payload["verify_cmd"], json!(fail_cmd));
    assert_eq!(payload["total_tests"], json!(4));
    assert_eq!(payload["passed_tests"], json!(3));
    assert_eq!(payload["failed_tests"], json!(1));
    assert_eq!(payload["duration_s"], json!(0.02));
    assert_eq!(
        payload["failure_signatures"],
        json!([
            "FAIL: test_bad (tests.test_x.TestBad)",
            "AssertionError: boom"
        ])
    );
    let fail_log = PathBuf::from(payload["log_path"].as_str().unwrap());
    assert_eq!(fail_log.parent().unwrap(), session.home.join(".gkh/logs"));
    assert!(fail_log
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("ci_failpkg_"));
    let fail_text = fs::read_to_string(&fail_log).expect("fail log readable");
    assert!(fail_text.contains("RETURNCODE: 1"));
    let receipt = &fail_result.provenance.commands[0];
    assert_eq!(receipt.argv, vec!["bash", "-c", fail_cmd]);
    assert_eq!(receipt.cwd, format!("{ws}/failpkg"));
    assert_eq!(receipt.returncode, 1);
    assert_sealed_receipt(receipt);

    // Brokered commands run with the isolated session environment ($HOME).
    session.write_file("envpkg/.keep", "");
    let env_cmd = r#"printf '%s\n' "$HOME""#;
    let env_result = mgr
        .plugin_invoke(
            "ci",
            "ci",
            Some(&object_args(
                json!({"path": "envpkg", "verify_cmd": env_cmd}),
            )),
            600,
        )
        .expect("ci env");
    let env_log = PathBuf::from(env_result.payload["log_path"].as_str().unwrap());
    let env_text = fs::read_to_string(&env_log).expect("env log readable");
    assert!(env_text.contains(&format!("--- STDOUT ---\n{home}\n")));
    assert!(!env_text.contains("/Users/jarad"));
    mgr.shutdown();
}

#[test]
fn executable_denial_quarantines_real_plugin_and_listing_shows_reason() {
    let session = TestSession::new();
    let mut mgr = manager(&session);
    {
        let cfg = mgr.config_mut();
        cfg.policy.allowed_exec = vec!["bash".to_string()];
    }
    let expected_reason =
        "gitops.git_status raised KernelError: host.exec denied: executable not allowlisted: 'git'";
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "."}))),
            400,
        )
        .expect("invoke returns refusal response");
    assert_quarantine_refusal(&response, "gitops", "git_status", expected_reason);
    assert_eq!(
        response.payload["error"],
        json!("plugin 'gitops' is quarantined; its results are not served. This is an honest refusal, not a plugin answer.")
    );
    assert_eq!(
        mgr.listing()["gitops"],
        json!(format!("gitops — QUARANTINED ({expected_reason})"))
    );
    let manifest = mgr.plugin_manifest("gitops").expect("sticky manifest");
    assert_eq!(manifest["loaded"], json!(true));
    assert_eq!(manifest["quarantined"], json!(true));
    assert_eq!(manifest["quarantine_reason"], json!(expected_reason));
    assert_eq!(
        manifest["repr"],
        json!("<PluginHandle gitops (quarantined)>")
    );
    assert_eq!(
        manifest["verbs"],
        registry_entry("gitops").unwrap().verbs_value()
    );
    let pid = mgr
        .sidecar_pid()
        .expect("sidecar alive after plugin quarantine");
    let second = mgr
        .plugin_invoke("gitops", "git_status", None, 400)
        .expect("second invoke refusal");
    assert_quarantine_refusal(&second, "gitops", "git_status", expected_reason);
    assert_eq!(mgr.sidecar_pid(), Some(pid), "no hidden sidecar restart");
    mgr.shutdown();
    assert!(!process_exists(pid));
}

#[test]
fn cwd_escape_symlink_and_invalid_cwd_quarantine_with_exact_messages() {
    let session = TestSession::new();
    let outside = session.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_str = outside.to_string_lossy().into_owned();

    // Parent-directory escape via plugin path argument.
    let mut mgr = manager(&session);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "../outside"}))),
            400,
        )
        .unwrap();
    let expected = format!(
        "gitops.git_status raised KernelError: host.exec denied: cwd outside workspace: {outside_str}"
    );
    assert_quarantine_refusal(&response, "gitops", "git_status", &expected);
    mgr.shutdown();

    // Symlink inside the workspace pointing outside must canonicalize outside.
    symlink(&outside, session.ws.join("escape-link")).unwrap();
    let mut mgr = manager(&session);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "escape-link"}))),
            400,
        )
        .unwrap();
    assert_quarantine_refusal(&response, "gitops", "git_status", &expected);
    mgr.shutdown();

    // Non-existent cwd is denied as invalid_cwd (not outside workspace).
    let missing = session
        .ws
        .join("missing-dir")
        .to_string_lossy()
        .into_owned();
    let mut mgr = manager(&session);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "missing-dir"}))),
            400,
        )
        .unwrap();
    let expected =
        format!("gitops.git_status raised KernelError: host.exec denied: invalid cwd: {missing}");
    assert_quarantine_refusal(&response, "gitops", "git_status", &expected);
    mgr.shutdown();
}

#[test]
fn broker_policy_denials_and_spawn_failure_propagate_as_callback_errors() {
    let session = TestSession::new();
    let outside = session.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_str = outside.to_string_lossy().into_owned();
    let ws = session.ws.to_string_lossy().into_owned();

    let mut mgr = manager_with_fault(&session, "policy");
    mgr.config_mut()
        .policy
        .allowed_exec
        .push("no-such-cli-xyz".to_string());
    let requests = json!([
        {"argv": ["git", "status", "--porcelain", "-b"]},
        {"argv": ["git", "rev-parse", "HEAD"], "cwd": "."},
        {"argv": ["sh", "-c", "echo hi"]},
        {"argv": ["git", "--version"], "env": {"PATH": "/tmp"}},
        {"argv": ["git", "--version"], "timeout": 901},
        {"argv": []},
        {"argv": "git"},
        {"argv": ["git", "status"], "cwd": outside_str},
        {"argv": ["git", "status"], "cwd": "missing-dir"},
        {"argv": ["no-such-cli-xyz"]}
    ]);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"requests": requests}))),
            5000,
        )
        .expect("policy probe response");
    assert_eq!(response.verb, "gitops.git_status");
    let callbacks = response.payload["callbacks"].as_array().unwrap();
    assert_eq!(callbacks.len(), 10);

    // 0: allowed command executed through run_command, sealed receipt.
    assert_eq!(callbacks[0]["kind"], json!("result"));
    let receipt = CommandReceipt::from_value(&callbacks[0]["receipt"]).unwrap();
    assert_eq!(receipt.argv, vec!["git", "status", "--porcelain", "-b"]);
    assert_eq!(receipt.cwd, ws);
    assert_sealed_receipt(&receipt);

    // 1: relative cwd resolved against canonical workspace.
    assert_eq!(callbacks[1]["kind"], json!("result"));
    let receipt = CommandReceipt::from_value(&callbacks[1]["receipt"]).unwrap();
    assert_eq!(receipt.cwd, ws);
    assert_sealed_receipt(&receipt);

    let expected_errors = [
        (
            "executable_not_allowlisted",
            json!(["sh", "-c", "echo hi"]),
            "host.exec denied: executable not allowlisted: 'sh'".to_string(),
            -32010,
        ),
        (
            "env_override_denied",
            json!(["git", "--version"]),
            "host.exec denied: environment override is not allowed by bridge policy".to_string(),
            -32010,
        ),
        (
            "timeout_exceeds_policy",
            json!(["git", "--version"]),
            "host.exec denied: timeout 901 exceeds bridge policy maximum 900s".to_string(),
            -32010,
        ),
        (
            "invalid_argv",
            json!([]),
            "host.exec denied: argv must be a non-empty array of strings".to_string(),
            -32010,
        ),
        (
            "invalid_argv",
            json!([]),
            "host.exec denied: argv must be a non-empty array of strings".to_string(),
            -32010,
        ),
        (
            "cwd_outside_workspace",
            json!(["git", "status"]),
            format!("host.exec denied: cwd outside workspace: {outside_str}"),
            -32010,
        ),
        (
            "invalid_cwd",
            json!(["git", "status"]),
            "host.exec denied: invalid cwd: missing-dir".to_string(),
            -32010,
        ),
    ];
    for (offset, (reason, argv, message, code)) in expected_errors.iter().enumerate() {
        let record = &callbacks[offset + 2];
        assert_eq!(record["kind"], json!("error"), "record {record:?}");
        assert_eq!(record["code"], json!(code));
        assert_eq!(record["message"], json!(message));
        assert_eq!(
            record["data"],
            json!({"kind": "exec_denied", "argv": argv, "reason": reason})
        );
    }

    // 9: allowlisted missing executable -> spawn_failed with run_command text.
    let spawn = &callbacks[9];
    assert_eq!(spawn["kind"], json!("error"));
    assert_eq!(spawn["code"], json!(-32011));
    assert_eq!(
        spawn["message"],
        json!(
            "required CLI not found on PATH: 'no-such-cli-xyz' ([Errno 2] No such file or directory: 'no-such-cli-xyz'). The kernel orchestrates real local CLIs; install it or fix PATH."
        )
    );
    assert_eq!(
        spawn["data"],
        json!({"kind": "spawn_failed", "argv": ["no-such-cli-xyz"], "reason": "spawn_failed"})
    );

    // Only successful callbacks appear in provenance, in order, validated.
    assert_eq!(response.provenance.commands.len(), 2);
    for receipt in &response.provenance.commands {
        assert_sealed_receipt(receipt);
    }
    mgr.shutdown();

    // Optional allow_env_override=true merges overrides onto session env.
    let mut mgr = manager_with_fault(&session, "policy");
    mgr.config_mut().policy.allow_env_override = true;
    let requests = json!([
        {
            "argv": ["bash", "-c", "printf '%s' \"$GKH_PROBE\""],
            "env": {"GKH_PROBE": "override-ok"}
        }
    ]);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"requests": requests}))),
            5000,
        )
        .unwrap();
    let callbacks = response.payload["callbacks"].as_array().unwrap();
    assert_eq!(callbacks[0]["kind"], json!("result"));
    let receipt = CommandReceipt::from_value(&callbacks[0]["receipt"]).unwrap();
    assert_eq!(receipt.stdout, "override-ok");
    assert_sealed_receipt(&receipt);
    mgr.shutdown();

    // A descriptor receipt not issued verbatim by host.exec quarantines.
    let mut mgr = manager_with_fault(&session, "policy");
    let requests = json!([{"argv": ["git", "--version"]}]);
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({
                "requests": requests,
                "tamper_receipt": true
            }))),
            5000,
        )
        .unwrap();
    let expected = "plugin gitops.git_status returned a receipt not issued by the host";
    assert_quarantine_refusal(&response, "gitops", "git_status", expected);
    assert_eq!(
        mgr.listing()["gitops"],
        json!(format!("gitops — QUARANTINED ({expected})"))
    );
    mgr.shutdown();
}

#[test]
fn sidecar_timeout_quarantines_with_protocol_error_and_kills_process() {
    let session = TestSession::new();
    let mut mgr = manager(&session);
    mgr.config_mut().policy.invoke_deadline_s = 1;
    // Load real ci plugin first so the sidecar is definitely running.
    let manifest = mgr.plugin_manifest("ci").expect("manifest ci");
    assert_eq!(manifest["quarantined"], json!(false));
    assert_eq!(manifest["loaded"], json!(true));
    let pid = mgr.sidecar_pid().expect("sidecar pid");
    let started = Instant::now();
    let response = mgr
        .plugin_invoke(
            "ci",
            "ci",
            Some(&object_args(json!({"verify_cmd": "sleep 5"}))),
            600,
        )
        .expect("timeout returns refusal");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "timeout took too long: {elapsed:?}"
    );
    let reason = "plugin host protocol error: request timed out";
    assert_quarantine_refusal(&response, "ci", "ci", reason);
    assert!(mgr.sidecar_pid().is_none(), "sidecar cleaned up on timeout");
    assert!(!process_exists(pid), "sidecar killed on timeout");
    assert_eq!(
        mgr.listing()["ci"],
        json!(format!("ci — QUARANTINED ({reason})"))
    );
    let second = mgr
        .plugin_invoke("ci", "ci", None, 600)
        .expect("subsequent invoke refusal");
    assert_quarantine_refusal(&second, "ci", "ci", reason);
    assert!(mgr.sidecar_pid().is_none(), "no automatic restart");
    mgr.shutdown();
}

#[test]
fn real_sidecar_killed_mid_invoke_quarantines_without_restart() {
    let session = TestSession::new();
    // Need a git-free ci invocation that sleeps in the broker while we kill
    // the sidecar; ci resolves default path from kernel cwd.
    session.write_file("dummy.txt", "x\n");
    let mut mgr = manager(&session);
    let manifest = mgr.plugin_manifest("ci").expect("manifest ci");
    assert_eq!(manifest["loaded"], json!(true));
    let pid = mgr.sidecar_pid().expect("sidecar pid");
    let killer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
    });
    let response = mgr
        .plugin_invoke(
            "ci",
            "ci",
            Some(&object_args(json!({"verify_cmd": "sleep 0.4"}))),
            600,
        )
        .expect("killed sidecar returns refusal");
    killer.join().unwrap();
    let reason = response.payload["original_failure"].as_str().unwrap();
    assert!(
        reason.starts_with("plugin host protocol error: "),
        "unexpected reason: {reason}"
    );
    assert_eq!(response.payload["quarantined"], json!(true));
    assert_eq!(response.payload["plugin"], json!("ci"));
    assert!(response.provenance.commands.is_empty());
    assert!(mgr.sidecar_pid().is_none());
    assert!(!process_exists(pid));
    assert!(mgr.listing()["ci"]
        .as_str()
        .unwrap()
        .starts_with("ci — QUARANTINED (plugin host protocol error: "));
    let second = mgr.plugin_invoke("ci", "ci", None, 600).unwrap();
    assert_eq!(second.payload["original_failure"], json!(reason));
    assert!(mgr.sidecar_pid().is_none());
    mgr.shutdown();
}

#[test]
fn crash_malformed_and_oversized_frames_quarantine_and_report_protocol_reasons() {
    let session = TestSession::new();

    // Abrupt process exit between manifest and invoke.
    let mut mgr = manager_with_fault(&session, "crash");
    let manifest = mgr.plugin_manifest("gitops").expect("fault manifest");
    assert_eq!(manifest["loaded"], json!(true));
    let response = mgr
        .plugin_invoke(
            "gitops",
            "git_status",
            Some(&object_args(json!({"path": "."}))),
            400,
        )
        .expect("crash returns refusal");
    let reason = response.payload["original_failure"].as_str().unwrap();
    assert!(
        reason.starts_with("plugin host protocol error: "),
        "unexpected reason: {reason}"
    );
    assert!(mgr.sidecar_pid().is_none());
    assert_eq!(
        mgr.plugin_manifest("gitops").unwrap()["quarantined"],
        json!(true)
    );
    assert_eq!(
        mgr.plugin_invoke("gitops", "git_status", None, 400)
            .unwrap()
            .payload["original_failure"],
        json!(reason)
    );
    mgr.shutdown();

    // Malformed JSON line from the sidecar -> manifest error + quarantine.
    let mut mgr = manager_with_fault(&session, "bad_json");
    let err = mgr.plugin_manifest("gitops").expect_err("malformed frame");
    let reason = match err {
        KernelError::Kernel(message) => message,
        other => panic!("expected KernelError, got {other:?}"),
    };
    assert!(
        reason.starts_with("plugin host protocol error: malformed JSON: "),
        "unexpected reason: {reason}"
    );
    assert!(mgr.sidecar_pid().is_none());
    assert_eq!(
        mgr.listing()["gitops"],
        json!(format!("gitops — QUARANTINED ({reason})"))
    );
    let handle = mgr.handle("gitops").unwrap();
    assert!(handle.quarantined);
    assert!(!handle.loaded);
    let refusal = mgr
        .plugin_invoke("gitops", "git_status", None, 400)
        .unwrap();
    assert_quarantine_refusal(&refusal, "gitops", "git_status", &reason);
    assert!(mgr.sidecar_pid().is_none());
    mgr.shutdown();

    // Frame exceeding 16 MiB -> exact reason and handle quarantine.
    let mut mgr = manager_with_fault(&session, "oversize");
    let err = mgr.plugin_manifest("gitops").expect_err("oversize frame");
    let reason = match err {
        KernelError::Kernel(message) => message,
        other => panic!("expected KernelError, got {other:?}"),
    };
    assert_eq!(reason, "plugin host protocol error: frame exceeds 16 MiB");
    assert!(mgr.sidecar_pid().is_none());
    assert_eq!(
        mgr.listing()["gitops"],
        json!(format!("gitops — QUARANTINED ({reason})"))
    );
    let refusal = mgr
        .plugin_invoke("gitops", "git_status", None, 400)
        .unwrap();
    assert_quarantine_refusal(&refusal, "gitops", "git_status", &reason);
    assert!(mgr.sidecar_pid().is_none());
    mgr.shutdown();
}

#[test]
fn sidecar_clean_shutdown_and_drop_reap_process() {
    let session = TestSession::new();
    let mut mgr = manager(&session);
    assert!(!mgr.bridge_is_spawned());
    let _ = mgr.listing();
    let _ = mgr.list_plugins_payload();
    assert!(!mgr.bridge_is_spawned());
    assert!(mgr.sidecar_pid().is_none());

    let manifest = mgr.plugin_manifest("gitops").expect("manifest");
    assert_eq!(manifest["loaded"], json!(true));
    let pid = mgr.sidecar_pid().expect("pid after manifest");
    assert!(process_exists(pid));
    mgr.shutdown();
    assert!(mgr.sidecar_pid().is_none());
    assert!(!process_exists(pid), "shutdown must reap sidecar");
    mgr.shutdown();

    // Drop path also reaps even without explicit shutdown.
    let dropped_pid = {
        let mut scoped = manager(&session);
        let _ = scoped.plugin_manifest("repomap").unwrap();
        let pid = scoped.sidecar_pid();
        assert!(pid.is_some());
        pid.unwrap()
    };
    assert!(!process_exists(dropped_pid));
}

#[test]
fn quarantine_response_builder_matches_contract_payload() {
    let session = TestSession::new();
    let ctx = session.session();
    let reason = "import of grounded_kernel.plugins.x failed: ImportError: boom";
    let response = build_quarantine_response(&ctx, "ci", "ci", reason);
    assert_quarantine_refusal(&response, "ci", "ci", reason);
    assert_eq!(response.payload["verb"], json!("ci"));
}

#[test]
fn plugin_host_and_in_scope_plugins_have_no_direct_spawn_and_no_copies() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    let plugin_host = repo_root.join("phase2/bridge/plugin_host.py");
    let host_source = fs::read_to_string(&plugin_host).expect("plugin_host.py readable");
    for forbidden in [
        "import subprocess",
        "from subprocess",
        "os.system",
        "os.popen",
        "import pty",
        "import multiprocessing",
        "from multiprocessing",
    ] {
        assert!(
            !host_source.contains(forbidden),
            "plugin_host.py must not contain {forbidden}"
        );
    }
    for needle in [
        "from grounded_kernel.errors import KernelError",
        "from grounded_kernel.receipts import CommandReceipt",
        "_PLUGIN_REGISTRY",
    ] {
        assert!(host_source.contains(needle), "plugin_host missing {needle}");
    }
    for name in ["gitops", "repomap", "ci"] {
        let plugin_path = repo_root
            .join("grounded-kernel/src/grounded_kernel/plugins")
            .join(format!("{name}.py"));
        let source = fs::read_to_string(&plugin_path).expect("real plugin readable");
        for forbidden in [
            "import subprocess",
            "from subprocess",
            "os.system",
            "os.popen",
            "import pty",
            "import multiprocessing",
        ] {
            assert!(
                !source.contains(forbidden),
                "{name}.py must route commands through ctx.run (found {forbidden})"
            );
        }
        assert!(
            !repo_root.join(format!("phase2/bridge/{name}.py")).exists(),
            "no copied plugin module for {name}"
        );
    }
    let plugins_rs = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("plugins.rs"),
    )
    .unwrap();
    assert!(
        !plugins_rs.contains("Command::new"),
        "plugins.rs must not spawn processes"
    );
    assert!(
        !plugins_rs.contains("std::process"),
        "plugins.rs must not use std::process"
    );
}
