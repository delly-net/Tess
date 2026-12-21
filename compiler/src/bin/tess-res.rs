//! `tess-res` — self-hosted Windows resource compiler (v0.5 M22L).
//!
//! Compiles the restricted `resources/tess.rc` subset (`ICON`, `VERSIONINFO`,
//! `StringFileInfo`, `VarFileInfo`) into a COFF x64 object with a `.rsrc`
//! section. No `llvm-rc`, `rc.exe` or other external tool is invoked.

use std::path::PathBuf;
use std::process::ExitCode;

use tessrc::res;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("tess-res: error: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let mut output: Option<PathBuf> = None;
    let mut input: Option<PathBuf> = None;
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
                output = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--output=") => {
                output = Some(PathBuf::from(&arg["--output=".len()..]));
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option `{arg}`")),
            _ => {
                if input.is_some() {
                    return Err(format!("unexpected extra input `{arg}`"));
                }
                input = Some(PathBuf::from(arg));
            }
        }
        index += 1;
    }

    let input = input
        .ok_or_else(|| "no input (usage: tess-res [-o <output.obj>] <script.rc>)".to_string())?;
    if !input.is_file() {
        return Err(format!("not a resource script: {}", input.display()));
    }
    let output = output.unwrap_or_else(|| input.with_extension("obj"));
    res::compile_file(&input, &output)?;
    println!("emitted {}", output.display());
    Ok(0)
}

fn print_help() {
    println!(
        "tess-res — Tess self-hosted Windows resource compiler (v0.5 M22L)

         Usage:
           tess-res [-o <output.obj>] <script.rc>

         Options:
           -h, --help             Print this help
           -o, --output <path>    Output COFF object (default `<script>.obj`)

         Supported resource statements:
           <id> ICON \"path.ico\"
           <id> VERSIONINFO ... (StringFileInfo, VarFileInfo)
"
    );
}
