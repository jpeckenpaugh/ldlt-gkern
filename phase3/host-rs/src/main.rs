//! CLI for `gkh-code-mode-host`.
//!
//! Exit 0 when a scenario completes (even with result status error/timeout);
//! exit 2 for CLI/IO/invalid input/schema/unsupported feature/missing runtime/
//! initialize failure. All harness errors are prefixed on stderr and no result
//! JSON is emitted for them.

use gkh_code_mode_host::extract::Language;
use gkh_code_mode_host::host::{self, HarnessError};
use gkh_code_mode_host::result::to_pretty_text;
use gkh_code_mode_host::VERSION_STRING;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

fn usage() -> HarnessError {
    HarnessError(format!(
        "usage: gkh-code-mode-host --version | run --input <path> [--output <path>] \
[--node <path>] [--python <path>] [--runtimes-dir <path>] | \
extract --language <javascript|python> --input <path> [--output <path>] \
  (version: {VERSION_STRING})"
    ))
}

fn parse_options(
    args: &[String],
    allowed: &[&str],
) -> Result<HashMap<String, String>, HarnessError> {
    let mut options = HashMap::new();
    let mut index = 0usize;
    while index < args.len() {
        let flag = &args[index];
        if !allowed.contains(&flag.as_str()) {
            return Err(HarnessError(format!("unknown option {flag:?}")));
        }
        if index + 1 >= args.len() {
            return Err(HarnessError(format!("option {flag} requires a value")));
        }
        if options.contains_key(flag) {
            return Err(HarnessError(format!("duplicate option {flag}")));
        }
        options.insert(flag.clone(), args[index + 1].clone());
        index += 2;
    }
    Ok(options)
}

fn required_option<'a>(
    options: &'a HashMap<String, String>,
    flag: &str,
) -> Result<&'a str, HarnessError> {
    options
        .get(flag)
        .map(String::as_str)
        .ok_or_else(|| HarnessError(format!("missing required option {flag}")))
}

fn write_output(value: &serde_json::Value, output: Option<&str>) -> Result<(), HarnessError> {
    let text = to_pretty_text(value).map_err(HarnessError::new)?;
    match output {
        None | Some("-") => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(text.as_bytes())
                .and_then(|_| stdout.flush())
                .map_err(|e| HarnessError(format!("write stdout: {e}")))
        }
        Some(path) => std::fs::write(Path::new(path), text.as_bytes())
            .map_err(|e| HarnessError(format!("write output {path}: {e}"))),
    }
}

fn run_command(args: &[String]) -> Result<(), HarnessError> {
    let options = parse_options(
        args,
        &[
            "--input",
            "--output",
            "--node",
            "--python",
            "--runtimes-dir",
        ],
    )?;
    let input_path = PathBuf::from(required_option(&options, "--input")?);
    let output = options.get("--output").map(String::as_str);
    let node = options.get("--node").map(String::as_str);
    let python = options.get("--python").map(String::as_str);
    let runtimes_dir = options.get("--runtimes-dir").map(String::as_str);
    let result = host::run_input_file(&input_path, node, python, runtimes_dir)?;
    write_output(&result, output)
}

fn extract_command(args: &[String]) -> Result<(), HarnessError> {
    let options = parse_options(args, &["--language", "--input", "--output"])?;
    let language_text = required_option(&options, "--language")?;
    let language = Language::parse_cli(language_text).ok_or_else(|| {
        HarnessError(format!(
            "invalid --language {language_text:?}; expected javascript|python (aliases js|py)"
        ))
    })?;
    let input_path = PathBuf::from(required_option(&options, "--input")?);
    let output = options.get("--output").map(String::as_str);
    let text = std::fs::read_to_string(&input_path)
        .map_err(|e| HarnessError(format!("read input {}: {e}", input_path.display())))?;
    let result = host::extract_text(language, &text, None, None, None)?;
    write_output(&result, output)
}

fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("{VERSION_STRING}");
        return 0;
    }
    let outcome = match args.first().map(String::as_str) {
        Some("run") => run_command(&args[1..]),
        Some("extract") => extract_command(&args[1..]),
        Some(other) => Err(HarnessError(format!("unknown subcommand {other:?}"))),
        None => Err(usage()),
    };
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("gkh-code-mode-host: harness error: {error}");
            2
        }
    }
}

fn main() {
    std::process::exit(real_main());
}
