//! `gkh-core-rs` CLI: `--version` and `run-scenario --input <path>
//! [--output <path>]` (exit 0 complete scenario, 2 harness/setup error).

use gkh_core_rs::scenario::{result_to_text, run_scenario_file};
use gkh_core_rs::VERSION_STRING;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn run(args: &[String]) -> Result<(), String> {
    if args.len() == 1 && args[0] == "--version" {
        println!("{VERSION_STRING}");
        return Ok(());
    }
    if args.first().map(String::as_str) != Some("run-scenario") {
        return Err(
            "usage: gkh-core-rs --version | gkh-core-rs run-scenario --input <path> [--output <path>]"
                .to_string(),
        );
    }
    let mut input: Option<PathBuf> = None;
    let mut output: Option<String> = None;
    let mut idx = 1usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--input" => {
                idx += 1;
                let Some(value) = args.get(idx) else {
                    return Err("--input requires a value".to_string());
                };
                input = Some(PathBuf::from(value));
            }
            "--output" => {
                idx += 1;
                let Some(value) = args.get(idx) else {
                    return Err("--output requires a value".to_string());
                };
                output = Some(value.clone());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        idx += 1;
    }
    let Some(input) = input else {
        return Err("run-scenario requires --input <path>".to_string());
    };
    let result = run_scenario_file(&input).map_err(|e| e.0)?;
    let text = result_to_text(&result);
    match output.as_deref() {
        None | Some("-") => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            lock.write_all(text.as_bytes())
                .map_err(|e| format!("write stdout: {e}"))?;
        }
        Some(path) => {
            let out_path = PathBuf::from(path);
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create output dir {}: {e}", parent.display()))?;
            }
            fs::write(&out_path, text.as_bytes())
                .map_err(|e| format!("write output {}: {e}", out_path.display()))?;
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = run(&args) {
        eprintln!("gkh-core-rs: harness error: {message}");
        std::process::exit(2);
    }
}
