//! `tessc` — Tess compiler driver (M0 frontend).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tessc::check_source;
use tessc::check_source_full;
use tessc::diagnostic::Severity;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("tessc: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let mut json = false;
    let mut syntax_only = false;
    let mut command: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            "-V" | "--version" => {
                println!("tessc {VERSION}");
                return Ok(0);
            }
            "--diagnostics" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--diagnostics`".to_string())?;
                json = parse_diagnostics_format(value)?;
            }
            _ if arg.starts_with("--diagnostics=") => {
                let value = &arg["--diagnostics=".len()..];
                json = parse_diagnostics_format(value)?;
            }
            "--syntax-only" => syntax_only = true,
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option `{arg}`"));
            }
            _ => {
                if command.is_none() {
                    command = Some(arg.to_string());
                } else {
                    paths.push(arg.to_string());
                }
            }
        }
        index += 1;
    }

    let command = command.unwrap_or_else(|| "check".to_string());
    if command != "check" {
        return Err(format!(
            "unsupported subcommand `{command}` (only `check` is implemented)"
        ));
    }
    if paths.is_empty() {
        return Err("missing input file or directory (usage: tessc check <path>...)".to_string());
    }

    let files = collect_tess_files(&paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }

    let mut error_count = 0usize;
    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("tessc: cannot read {display}: {err}");
                error_count += 1;
                continue;
            }
        };

        let outcome = if syntax_only {
            check_source(&source)
        } else {
            check_source_full(&source)
        };
        for diagnostic in &outcome.diagnostics {
            if matches!(diagnostic.severity, Severity::Error) {
                error_count += 1;
            }
            if json {
                println!("{}", diagnostic.to_json(&display));
            } else {
                print!("{}", diagnostic.render_human(&display, &source));
            }
        }
    }

    if !json {
        if error_count == 0 {
            println!("checked {} file(s): no errors", files.len());
        } else {
            eprintln!("checked {} file(s): {} error(s)", files.len(), error_count);
        }
    }

    Ok(if error_count == 0 { 0 } else { 1 })
}

fn parse_diagnostics_format(value: &str) -> Result<bool, String> {
    match value {
        "json" | "jsonl" => Ok(true),
        "human" | "text" | "pretty" => Ok(false),
        other => Err(format!("unknown diagnostics format `{other}`")),
    }
}

fn collect_tess_files(paths: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        if !path.exists() {
            return Err(format!("path not found: {raw}"));
        }
        if path.is_file() {
            files.push(path.to_path_buf());
        } else if path.is_dir() {
            collect_dir(path, &mut files)?;
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("cannot read directory {}: {err}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_dir(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "tess") {
            out.push(path);
        }
    }
    Ok(())
}

fn print_help() {
    println!(
        "tessc {VERSION} — Tess compiler frontend (M1)\n\
         \n\
         Usage:\n\
         \x20 tessc check [--diagnostics=json|human] [--syntax-only] <file-or-directory>...\n\
         \n\
         Options:\n\
         \x20 -h, --help              Print this help\n\
         \x20 -V, --version           Print version\n\
         \x20 --diagnostics=json      Emit diagnostics as JSON Lines (§7.3)\n\
         \x20 --diagnostics=human     Emit human-readable diagnostics (default)\n\
         \x20 --syntax-only           Only lex and parse (skip M1 semantic checks)\n"
    );
}
