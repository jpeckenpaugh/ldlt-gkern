//! CLI for `gkh-adapter-host` (PROTOCOL.md §8).

use gkh_adapter_host::canonical_json;
use gkh_adapter_host::engine::{perform_bench, perform_discover, perform_invoke};
use gkh_adapter_host::policy::{load_descriptor, load_policy};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::process::exit;

fn fail_input(msg: &str) -> ! {
    eprintln!("gkh-adapter-host: {}", msg);
    exit(2);
}

fn output_line(value: &Value) -> ! {
    let mut bytes = canonical_json(value);
    bytes.push(b'\n');
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    if lock.write_all(&bytes).and_then(|_| lock.flush()).is_err() {
        eprintln!("gkh-adapter-host: failed to write stdout");
        exit(1);
    }
    exit(0);
}

fn parse_flags(args: &[String], allowed: &[&str]) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with("--") || arg == "--" {
            return Err(format!("unexpected argument '{}'", arg));
        }
        let (name, inline_val) = match arg.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (arg.as_str(), None),
        };
        if !allowed.contains(&name) {
            return Err(format!("unknown flag '{}'", name));
        }
        let value = match inline_val {
            Some(v) => v,
            None => {
                i += 1;
                if i >= args.len() {
                    return Err(format!("missing value for flag '{}'", name));
                }
                args[i].clone()
            }
        };
        map.insert(name.to_string(), value);
        i += 1;
    }
    Ok(map)
}

fn require_flag<'a>(flags: &'a HashMap<String, String>, name: &str) -> Result<&'a String, String> {
    flags
        .get(name)
        .ok_or_else(|| format!("missing required flag '{}'", name))
}

fn parse_args_json(raw: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid --args JSON: {}", e))?;
    if !v.is_object() {
        return Err("--args must be a JSON object".to_string());
    }
    Ok(v)
}

fn parse_budget(flags: &HashMap<String, String>) -> Result<u64, String> {
    match flags.get("--budget") {
        None => Ok(400),
        Some(s) => {
            let n: i64 = s
                .parse()
                .map_err(|_| format!("invalid --budget '{}'", s))?;
            if !(1..=1_000_000).contains(&n) {
                return Err("--budget must be in 1..=1000000".to_string());
            }
            Ok(n as u64)
        }
    }
}

fn main() {
    let result = std::panic::catch_unwind(run);
    if result.is_err() {
        eprintln!("gkh-adapter-host: internal host failure");
        exit(1);
    }
    exit(0);
}

fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        fail_input("missing subcommand (expected discover, invoke, or bench)");
    }
    if args[0] == "--version" {
        if args.len() != 1 {
            fail_input("--version takes no additional arguments");
        }
        let line = "gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n";
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        if lock.write_all(line.as_bytes()).and_then(|_| lock.flush()).is_err() {
            eprintln!("gkh-adapter-host: failed to write stdout");
            exit(1);
        }
        exit(0);
    }
    match args[0].as_str() {
        "discover" => {
            let flags = match parse_flags(&args[1..], &["--adapter", "--policy", "--task"]) {
                Ok(f) => f,
                Err(e) => fail_input(&e),
            };
            let adapter = match require_flag(&flags, "--adapter") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let policy_path = match require_flag(&flags, "--policy") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let descriptor = match load_descriptor(std::path::Path::new(adapter)) {
                Ok(d) => d,
                Err(e) => fail_input(&e),
            };
            let policy = match load_policy(std::path::Path::new(policy_path)) {
                Ok(p) => p,
                Err(e) => fail_input(&e),
            };
            let task = flags.get("--task").map(|s| s.as_str());
            let result = perform_discover(descriptor, policy, task);
            output_line(&result);
        }
        "invoke" => {
            let flags = match parse_flags(
                &args[1..],
                &["--adapter", "--policy", "--verb", "--args", "--budget"],
            ) {
                Ok(f) => f,
                Err(e) => fail_input(&e),
            };
            let adapter = match require_flag(&flags, "--adapter") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let policy_path = match require_flag(&flags, "--policy") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let verb = match require_flag(&flags, "--verb") {
                Ok(v) => v.clone(),
                Err(e) => fail_input(&e),
            };
            if verb.is_empty() {
                fail_input("--verb must be non-empty");
            }
            let args_raw = match require_flag(&flags, "--args") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let parsed_args = match parse_args_json(args_raw) {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let budget = match parse_budget(&flags) {
                Ok(b) => b,
                Err(e) => fail_input(&e),
            };
            let descriptor = match load_descriptor(std::path::Path::new(adapter)) {
                Ok(d) => d,
                Err(e) => fail_input(&e),
            };
            let policy = match load_policy(std::path::Path::new(policy_path)) {
                Ok(p) => p,
                Err(e) => fail_input(&e),
            };
            let result = perform_invoke(descriptor, policy, verb, parsed_args, budget);
            output_line(&result);
        }
        "bench" => {
            let flags = match parse_flags(
                &args[1..],
                &[
                    "--adapter",
                    "--policy",
                    "--verb",
                    "--args",
                    "--budget",
                    "--iterations",
                ],
            ) {
                Ok(f) => f,
                Err(e) => fail_input(&e),
            };
            let adapter = match require_flag(&flags, "--adapter") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let policy_path = match require_flag(&flags, "--policy") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let verb = match require_flag(&flags, "--verb") {
                Ok(v) => v.clone(),
                Err(e) => fail_input(&e),
            };
            if verb.is_empty() {
                fail_input("--verb must be non-empty");
            }
            let args_raw = match require_flag(&flags, "--args") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let parsed_args = match parse_args_json(args_raw) {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let budget = match parse_budget(&flags) {
                Ok(b) => b,
                Err(e) => fail_input(&e),
            };
            let iterations_raw = match require_flag(&flags, "--iterations") {
                Ok(v) => v,
                Err(e) => fail_input(&e),
            };
            let iterations: i64 = match iterations_raw.parse() {
                Ok(n) => n,
                Err(_) => fail_input(&format!("invalid --iterations '{}'", iterations_raw)),
            };
            if !(1..=10_000).contains(&iterations) {
                fail_input("--iterations must be in 1..=10000");
            }
            let descriptor = match load_descriptor(std::path::Path::new(adapter)) {
                Ok(d) => d,
                Err(e) => fail_input(&e),
            };
            let policy = match load_policy(std::path::Path::new(policy_path)) {
                Ok(p) => p,
                Err(e) => fail_input(&e),
            };
            let result = perform_bench(
                descriptor,
                policy,
                verb,
                parsed_args,
                budget,
                iterations as u64,
            );
            output_line(&result);
        }
        other => fail_input(&format!("unknown subcommand '{}'", other)),
    }
}
