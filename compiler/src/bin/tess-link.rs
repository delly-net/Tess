//! `tess-link` — self-hosted ELF64/PE32+ linker (v0.5 M22A/M22B/M22F/M22J/M22K/M22L).

use std::path::PathBuf;
use std::process::ExitCode;

use tessrc::link::{self, LinkOptions};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("tess-link: error: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let mut options = LinkOptions {
        target: tessrc::target::TargetSpec::host_triple().to_string(),
        ..LinkOptions::default()
    };
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            "-o" | "--output" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `-o/--output`".to_string())?;
                options.output = PathBuf::from(value);
            }
            _ if arg.starts_with("--output=") => {
                options.output = PathBuf::from(&arg["--output=".len()..]);
            }
            "--entry" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--entry`".to_string())?;
                options.entry = Some(value.clone());
            }
            _ if arg.starts_with("--entry=") => {
                options.entry = Some(arg["--entry=".len()..].to_string());
            }
            "--target" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--target`".to_string())?;
                options.target = value.clone();
            }
            _ if arg.starts_with("--target=") => {
                options.target = arg["--target=".len()..].to_string();
            }
            "--print-map" => options.print_map = true,
            "--shared" => options.shared = true,
            "--allow-import" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--allow-import`".to_string())?;
                options
                    .allow_imports
                    .push(link::ImportAllow::system(value.clone()));
            }
            _ if arg.starts_with("--allow-import=") => {
                options
                    .allow_imports
                    .push(link::ImportAllow::system(
                        arg["--allow-import=".len()..].to_string(),
                    ));
            }
            "--allow-import-from" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--allow-import-from`".to_string())?;
                options
                    .allow_imports
                    .push(parse_import_from(value)?);
            }
            _ if arg.starts_with("--allow-import-from=") => {
                options
                    .allow_imports
                    .push(parse_import_from(&arg["--allow-import-from=".len()..])?);
            }
            "--export" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--export`".to_string())?;
                options.exports.push(value.clone());
            }
            _ if arg.starts_with("--export=") => {
                options
                    .exports
                    .push(arg["--export=".len()..].to_string());
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option `{arg}`")),
            _ => options.inputs.push(PathBuf::from(arg)),
        }
        index += 1;
    }

    if options.inputs.is_empty() {
        return Err(
            "no input files (usage: tess-link [options] <object-or-archive>...)".to_string(),
        );
    }
    if options.output.as_os_str().is_empty() {
        options.output = PathBuf::from("a.out");
    }

    match link::link(&options) {
        Ok(summary) => {
            if options.print_map {
                print!("{}", summary.map_text());
            }
            println!("linked {}", options.output.display());
            Ok(0)
        }
        Err(message) => Err(message),
    }
}

/// Parse `--allow-import-from <library>:<symbol>` (v0.6.2).
fn parse_import_from(spec: &str) -> Result<link::ImportAllow, String> {
    let Some((library, symbol)) = spec.split_once(':') else {
        return Err(format!(
            "`--allow-import-from` expects `<library>:<symbol>`, found `{spec}`"
        ));
    };
    if library.is_empty() || symbol.is_empty() {
        return Err(format!(
            "`--allow-import-from` expects `<library>:<symbol>`, found `{spec}`"
        ));
    }
    Ok(link::ImportAllow::from_library(symbol, library))
}

fn print_help() {
    println!(
        "tess-link — Tess self-hosted ELF64/PE32+ linker (v0.5 M22A/M22B/M22F/M22J/M22K/M22L)

         Usage:
           tess-link [-o <output>] [--entry <symbol>] [--target <triple>]
                     [--shared] [--export <symbol>]... [--print-map] <object-or-archive>...

         Options:
           -h, --help              Print this help
           -o, --output <path>     Output executable (default `a.out`)
           --entry <symbol>        Entry symbol (default `_start`)
           --target <triple>       Target triple (x86_64-unknown-linux-gnu ELF,
                                   x86_64-pc-windows-msvc PE32+ COFF)
           --shared                Emit an ET_DYN Linux shared object (M22F)
           --export <symbol>       Also export this symbol from an archive member (M22G/M23D)
                                   or a PE32+ Windows DLL (M22K)
           --allow-import <symbol> Allow an undefined system-library import (v0.6.1);
                                   repeatable (libc.so.6 / kernel32.dll)
           --allow-import-from <library>:<symbol>
                                   Allow an import from a named third-party library
                                   (v0.6.2); repeatable
           --print-map             Print the resolved symbol map
"
    );
}
