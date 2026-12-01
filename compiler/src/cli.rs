//! Command-line driver shared by the `tessc` and `tess` binaries.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::check::TypeTable;
use crate::codegen::{self, BuildError};
use crate::diagnostic::Severity;
use crate::json;
use crate::{check_source, check_source_typed};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Entry point used by both binary targets.
pub fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("tessc: {message}");
            ExitCode::from(2)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Check,
    Build,
    Run,
    Test,
}

impl Subcommand {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "check" => Subcommand::Check,
            "build" => Subcommand::Build,
            "run" => Subcommand::Run,
            "test" => Subcommand::Test,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Subcommand::Check => "check",
            Subcommand::Build => "build",
            Subcommand::Run => "run",
            Subcommand::Test => "test",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestFormat {
    Tap,
    Json,
}

impl TestFormat {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "tap" | "text" => Ok(TestFormat::Tap),
            "json" | "jsonl" => Ok(TestFormat::Json),
            other => Err(format!("unknown test format `{other}`")),
        }
    }
}

#[derive(Debug)]
struct Options {
    json: bool,
    syntax_only: bool,
    emit_llvm: bool,
    output: Option<PathBuf>,
    program_args: Vec<String>,
    test_format: TestFormat,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            json: false,
            syntax_only: false,
            emit_llvm: false,
            output: None,
            program_args: Vec::new(),
            test_format: TestFormat::Tap,
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let mut options = Options::default();
    let mut command: Option<Subcommand> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut index = 0;
    let mut after_separator = false;

    while index < args.len() {
        let arg = args[index].as_str();

        if after_separator {
            options.program_args.push(arg.to_string());
            index += 1;
            continue;
        }

        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            "-V" | "--version" => {
                println!("tessc {VERSION} (M3)");
                return Ok(0);
            }
            "--diagnostics" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--diagnostics`".to_string())?;
                options.json = parse_diagnostics_format(value)?;
            }
            _ if arg.starts_with("--diagnostics=") => {
                options.json = parse_diagnostics_format(&arg["--diagnostics=".len()..])?;
            }
            "--syntax-only" => options.syntax_only = true,
            "--emit-llvm" => options.emit_llvm = true,
            "--format" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--format`".to_string())?;
                options.test_format = TestFormat::parse(value)?;
            }
            _ if arg.starts_with("--format=") => {
                options.test_format = TestFormat::parse(&arg["--format=".len()..])?;
            }
            "-o" | "--output" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `-o/--output`".to_string())?;
                options.output = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--output=") => {
                options.output = Some(PathBuf::from(&arg["--output=".len()..]));
            }
            "--" => after_separator = true,
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option `{arg}`"));
            }
            _ => {
                if command.is_none() {
                    if let Some(parsed) = Subcommand::parse(arg) {
                        command = Some(parsed);
                    } else {
                        paths.push(arg.to_string());
                    }
                } else {
                    paths.push(arg.to_string());
                }
            }
        }
        index += 1;
    }

    let command = command.unwrap_or(Subcommand::Check);
    if paths.is_empty() {
        return Err(format!(
            "missing input file or directory (usage: tessc {} <path>...)",
            command.name()
        ));
    }

    match command {
        Subcommand::Check => run_check(&paths, &options),
        Subcommand::Build => run_build(&paths, &options),
        Subcommand::Run => run_run(&paths, &options),
        Subcommand::Test => run_test(&paths, &options),
    }
}

fn run_check(paths: &[String], options: &Options) -> Result<u8, String> {
    let files = collect_tess_files(paths)?;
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

        let outcome = if options.syntax_only {
            check_source(&source)
        } else {
            check_source_typed(&source).0
        };
        error_count += print_diagnostics(&outcome.diagnostics, &display, &source, options.json);
    }

    if !options.json {
        if error_count == 0 {
            println!("checked {} file(s): no errors", files.len());
        } else {
            eprintln!("checked {} file(s): {} error(s)", files.len(), error_count);
        }
    }

    Ok(if error_count == 0 { 0 } else { 1 })
}

fn run_build(paths: &[String], options: &Options) -> Result<u8, String> {
    let source_path = single_source(paths)?;
    let Some((program, table)) = parse_and_check(&source_path, options)? else {
        return Ok(1);
    };

    let output = options
        .output
        .clone()
        .unwrap_or_else(|| default_output(&source_path));

    match codegen::build_executable_typed(
        &program,
        &table,
        &source_path,
        &output,
        options.emit_llvm,
    ) {
        Ok(output) => {
            println!("built {}", output.display());
            Ok(0)
        }
        Err(BuildError::Diagnostics(diagnostics)) => {
            let source = fs::read_to_string(&source_path).unwrap_or_default();
            let display = source_path.to_string_lossy().to_string();
            print_diagnostics(&diagnostics, &display, &source, options.json);
            Ok(1)
        }
        Err(BuildError::Message(message)) => Err(message),
    }
}

fn run_run(paths: &[String], options: &Options) -> Result<u8, String> {
    let source_path = single_source(paths)?;
    let Some((program, table)) = parse_and_check(&source_path, options)? else {
        return Ok(1);
    };

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("tess-run-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir)
        .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
    let executable = temp_dir.join(if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    });

    let build_result = codegen::build_executable_typed(
        &program,
        &table,
        &source_path,
        &executable,
        options.emit_llvm,
    );
    if let Err(error) = build_result {
        let _ = fs::remove_dir_all(&temp_dir);
        return match error {
            BuildError::Diagnostics(diagnostics) => {
                let source = fs::read_to_string(&source_path).unwrap_or_default();
                let display = source_path.to_string_lossy().to_string();
                print_diagnostics(&diagnostics, &display, &source, options.json);
                Ok(1)
            }
            BuildError::Message(message) => Err(message),
        };
    }

    let status = Command::new(&executable)
        .args(&options.program_args)
        .status()
        .map_err(|err| format!("cannot run {}: {err}", executable.display()));
    let _ = fs::remove_dir_all(&temp_dir);

    let status = status?;
    Ok(status
        .code()
        .map(|code| code.clamp(0, 255) as u8)
        .unwrap_or(1))
}

struct TestSuite {
    file: PathBuf,
    program: crate::ast::Program,
    table: TypeTable,
    names: Vec<String>,
}

fn run_test(paths: &[String], options: &Options) -> Result<u8, String> {
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }

    let mut suites: Vec<TestSuite> = Vec::new();
    let mut reported_failures = 0usize;
    let mut total_tests = 0usize;

    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source =
            fs::read_to_string(file).map_err(|err| format!("cannot read {display}: {err}"))?;
        let (outcome, table) = check_source_typed(&source);
        let errors = print_diagnostics(&outcome.diagnostics, &display, &source, options.json);
        if errors > 0 {
            reported_failures += 1;
            if matches!(options.test_format, TestFormat::Tap) {
                total_tests += 1;
                suites.push(TestSuite {
                    file: file.clone(),
                    program: outcome.program,
                    table: TypeTable::default(),
                    names: vec![format!("{display}: compile error")],
                });
            }
            continue;
        }
        let names: Vec<String> = outcome
            .program
            .decls
            .iter()
            .filter_map(|decl| match decl {
                crate::ast::Decl::Test(test) => Some(test.description.clone()),
                _ => None,
            })
            .collect();
        total_tests += names.len();
        if !names.is_empty() {
            suites.push(TestSuite {
                file: file.clone(),
                program: outcome.program,
                table,
                names,
            });
        }
    }

    if matches!(options.test_format, TestFormat::Tap) {
        println!("TAP version 13");
        println!("1..{total_tests}");
    }

    let mut index = 0usize;
    let mut failed = reported_failures;
    for suite in &suites {
        if suite.table.is_empty() {
            for name in &suite.names {
                index += 1;
                emit_test_line(options.test_format, &suite.file, index, name, false, 1);
            }
            continue;
        }

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp_dir = env::temp_dir().join(format!("tess-test-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&temp_dir)
            .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
        let executable = temp_dir.join(if cfg!(windows) { "tests.exe" } else { "tests" });
        let build = codegen::build_test_executable(
            &suite.program,
            &suite.table,
            &suite.file,
            &executable,
            options.emit_llvm,
        );
        if let Err(error) = build {
            let _ = fs::remove_dir_all(&temp_dir);
            match error {
                BuildError::Diagnostics(diagnostics) => {
                    let source = fs::read_to_string(&suite.file).unwrap_or_default();
                    let display = suite.file.to_string_lossy().to_string();
                    print_diagnostics(&diagnostics, &display, &source, options.json);
                }
                BuildError::Message(message) => return Err(message),
            }
            for name in &suite.names {
                index += 1;
                failed += 1;
                emit_test_line(options.test_format, &suite.file, index, name, false, 1);
            }
            continue;
        }

        for (case, name) in suite.names.iter().enumerate() {
            let output = Command::new(&executable)
                .arg(case.to_string())
                .output()
                .map_err(|err| format!("cannot run {}: {err}", executable.display()))?;
            let passed = output.status.success();
            index += 1;
            if !passed {
                failed += 1;
            }
            emit_test_line(
                options.test_format,
                &suite.file,
                index,
                name,
                passed,
                output.status.code().unwrap_or(1),
            );
            if !passed && matches!(options.test_format, TestFormat::Tap) {
                let stderr = String::from_utf8_lossy(&output.stderr);
                for line in stderr.lines() {
                    println!("  # {line}");
                }
            }
        }
        let _ = fs::remove_dir_all(&temp_dir);
    }

    Ok(if failed == 0 { 0 } else { 1 })
}

fn emit_test_line(
    format: TestFormat,
    file: &Path,
    index: usize,
    name: &str,
    passed: bool,
    code: i32,
) {
    match format {
        TestFormat::Tap => {
            let status = if passed { "ok" } else { "not ok" };
            println!("{status} {index} - {name}");
        }
        TestFormat::Json => {
            println!(
                "{{\"file\":{},\"index\":{index},\"name\":{},\"status\":{},\"exit\":{code}}}",
                json::quoted(&file.to_string_lossy()),
                json::quoted(name),
                json::quoted(if passed { "ok" } else { "failed" }),
            );
        }
    }
}

fn parse_and_check(
    path: &Path,
    options: &Options,
) -> Result<Option<(crate::ast::Program, TypeTable)>, String> {
    let display = path.to_string_lossy().to_string();
    let source = fs::read_to_string(path).map_err(|err| format!("cannot read {display}: {err}"))?;
    let (outcome, table) = if options.syntax_only {
        (check_source(&source), TypeTable::default())
    } else {
        check_source_typed(&source)
    };
    let errors = print_diagnostics(&outcome.diagnostics, &display, &source, options.json);
    if errors > 0 {
        return Ok(None);
    }
    Ok(Some((outcome.program, table)))
}

fn single_source(paths: &[String]) -> Result<PathBuf, String> {
    if paths.len() != 1 {
        return Err("build/run expect exactly one source file".to_string());
    }
    let path = PathBuf::from(&paths[0]);
    if !path.is_file() {
        return Err(format!("not a source file: {}", path.display()));
    }
    if path.extension().and_then(|ext| ext.to_str()) != Some("tess") {
        return Err(format!("expected a `.tess` file: {}", path.display()));
    }
    Ok(path)
}

fn default_output(source: &Path) -> PathBuf {
    if cfg!(windows) {
        source.with_extension("exe")
    } else {
        source.with_extension("")
    }
}

fn print_diagnostics(
    diagnostics: &[crate::diagnostic::Diagnostic],
    display: &str,
    source: &str,
    json: bool,
) -> usize {
    let mut errors = 0usize;
    for diagnostic in diagnostics {
        if matches!(diagnostic.severity, Severity::Error) {
            errors += 1;
        }
        if json {
            println!("{}", diagnostic.to_json(display));
        } else {
            print!("{}", diagnostic.render_human(display, source));
        }
    }
    errors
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
        "tessc {VERSION} — Tess compiler (M3: complete language)\n\
         \n\
         Usage:\n\
         \x20 tessc check [--diagnostics=json|human] [--syntax-only] <file-or-directory>...\n\
         \x20 tessc build [-o <output>] [--emit-llvm] [--diagnostics=json|human] <file.tess>\n\
         \x20 tessc run [--diagnostics=json|human] <file.tess> [-- <program args>...]\n\
         \x20 tessc test [--format=tap|json] [--emit-llvm] <file-or-directory>...\n\
         \n\
         Options:\n\
         \x20 -h, --help              Print this help\n\
         \x20 -V, --version           Print version\n\
         \x20 --diagnostics=json      Emit diagnostics as JSON Lines (§7.3)\n\
         \x20 --diagnostics=human     Emit human-readable diagnostics (default)\n\
         \x20 --syntax-only           Only lex and parse (skip M1 semantic checks)\n\
         \x20 -o, --output <path>     Output executable path for `build`\n\
         \x20 --emit-llvm             Also write the generated LLVM IR (`.ll`)\n\
         \x20 --format=tap|json       Test report format (default tap)\n"
    );
}
