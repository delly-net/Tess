//! Command-line driver shared by the `tessc` and `tess` binaries.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::abi;
use crate::check::TypeTable;
use crate::codegen::{self, BuildError, CodegenOptions};
use crate::diagnostic::Severity;
use crate::{check_source, check_source_typed, dap, doc, fmt, json};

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
    Fmt,
    Doc,
    Dap,
    Abi,
}

impl Subcommand {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "check" => Subcommand::Check,
            "build" => Subcommand::Build,
            "run" => Subcommand::Run,
            "test" => Subcommand::Test,
            "fmt" => Subcommand::Fmt,
            "doc" => Subcommand::Doc,
            "dap" => Subcommand::Dap,
            "abi" => Subcommand::Abi,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Subcommand::Check => "check",
            Subcommand::Build => "build",
            Subcommand::Run => "run",
            Subcommand::Test => "test",
            Subcommand::Fmt => "fmt",
            Subcommand::Doc => "doc",
            Subcommand::Dap => "dap",
            Subcommand::Abi => "abi",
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

#[derive(Debug, Default)]
struct Options {
    json: bool,
    syntax_only: bool,
    emit_llvm: bool,
    llvm_only: bool,
    debug: bool,
    json_errors: bool,
    check: bool,
    lib: bool,
    manifest: Option<PathBuf>,
    library: Option<PathBuf>,
    output: Option<PathBuf>,
    format: Option<String>,
    link_args: Vec<String>,
    program_args: Vec<String>,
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
                println!("tessc {VERSION} (M0-M11)");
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
            "--llvm-only" => options.llvm_only = true,
            "--debug" => options.debug = true,
            "--json-errors" => options.json_errors = true,
            "--check" => options.check = true,
            "--lib" => options.lib = true,
            "--manifest" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--manifest`".to_string())?;
                options.manifest = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--manifest=") => {
                options.manifest = Some(PathBuf::from(&arg["--manifest=".len()..]));
            }
            "--library" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--library`".to_string())?;
                options.library = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--library=") => {
                options.library = Some(PathBuf::from(&arg["--library=".len()..]));
            }
            "--format" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--format`".to_string())?;
                options.format = Some(value.clone());
            }
            _ if arg.starts_with("--format=") => {
                options.format = Some(arg["--format=".len()..].to_string());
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
            "--link-arg" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--link-arg`".to_string())?;
                options.link_args.push(value.clone());
            }
            _ if arg.starts_with("--link-arg=") => {
                options
                    .link_args
                    .push(arg["--link-arg=".len()..].to_string());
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
    let lib_build = options.lib && matches!(command, Subcommand::Check | Subcommand::Build);
    if paths.is_empty() && command != Subcommand::Dap && !lib_build {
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
        Subcommand::Fmt => run_fmt(&paths, &options),
        Subcommand::Doc => run_doc(&paths, &options),
        Subcommand::Dap => run_dap(&paths, &options),
        Subcommand::Abi => run_abi(&paths, &options),
    }
}

fn run_check(paths: &[String], options: &Options) -> Result<u8, String> {
    if options.lib {
        return run_check_lib(options);
    }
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
    if options.lib {
        return run_build_lib(options);
    }
    let source_path = single_source(paths)?;
    let Some((program, table)) = parse_and_check(&source_path, options)? else {
        return Ok(1);
    };

    let output = options
        .output
        .clone()
        .unwrap_or_else(|| default_output(&source_path));

    match codegen::build_executable_typed_with(
        &program,
        &table,
        &source_path,
        &output,
        options.emit_llvm,
        &codegen_options(options, &source_path),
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

    let build_result = codegen::build_executable_typed_with(
        &program,
        &table,
        &source_path,
        &executable,
        options.emit_llvm,
        &codegen_options(options, &source_path),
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
    let test_format = TestFormat::parse(options.format.as_deref().unwrap_or("tap"))?;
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
            if matches!(test_format, TestFormat::Tap) {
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

    if matches!(test_format, TestFormat::Tap) {
        println!("TAP version 13");
        println!("1..{total_tests}");
    }

    let mut index = 0usize;
    let mut failed = reported_failures;
    for suite in &suites {
        if suite.table.is_empty() {
            for name in &suite.names {
                index += 1;
                emit_test_line(test_format, &suite.file, index, name, false, 1);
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
        let build = codegen::build_test_executable_with(
            &suite.program,
            &suite.table,
            &suite.file,
            &executable,
            options.emit_llvm,
            &codegen_options(options, &suite.file),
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
                emit_test_line(test_format, &suite.file, index, name, false, 1);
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
                test_format,
                &suite.file,
                index,
                name,
                passed,
                output.status.code().unwrap_or(1),
            );
            if !passed && matches!(test_format, TestFormat::Tap) {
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

fn codegen_options(options: &Options, source_path: &Path) -> CodegenOptions {
    CodegenOptions {
        debug: options.debug,
        json_errors: options.json_errors,
        source_file: source_path.to_string_lossy().to_string(),
        link_args: options.link_args.clone(),
        cdylib: false,
    }
}

fn run_fmt(paths: &[String], options: &Options) -> Result<u8, String> {
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }
    let mut changed = 0usize;
    let mut errors = 0usize;
    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source =
            fs::read_to_string(file).map_err(|err| format!("cannot read {display}: {err}"))?;
        match fmt::format_source(&source) {
            Ok(formatted) => {
                if formatted != source {
                    changed += 1;
                    if options.check {
                        println!("{display}");
                    } else {
                        fs::write(file, formatted)
                            .map_err(|err| format!("cannot write {display}: {err}"))?;
                        println!("formatted {display}");
                    }
                }
            }
            Err(diagnostics) => {
                errors += 1;
                print_diagnostics(&diagnostics, &display, &source, options.json);
            }
        }
    }
    if errors > 0 {
        return Ok(1);
    }
    if options.check && changed > 0 {
        return Ok(1);
    }
    Ok(0)
}

fn run_doc(paths: &[String], options: &Options) -> Result<u8, String> {
    let format = match options.format.as_deref().unwrap_or("md") {
        "md" | "markdown" => doc::DocFormat::Markdown,
        "html" => doc::DocFormat::Html,
        other => return Err(format!("unknown doc format `{other}`")),
    };
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }
    let mut rendered: Vec<(PathBuf, String)> = Vec::new();
    let mut errors = 0usize;
    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source =
            fs::read_to_string(file).map_err(|err| format!("cannot read {display}: {err}"))?;
        let module = file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("module");
        match doc::generate(&source, module, format) {
            Ok(text) => rendered.push((file.clone(), text)),
            Err(diagnostics) => {
                errors += 1;
                print_diagnostics(&diagnostics, &display, &source, options.json);
            }
        }
    }
    if errors > 0 {
        return Ok(1);
    }
    let extension = match format {
        doc::DocFormat::Markdown => "md",
        doc::DocFormat::Html => "html",
    };
    match &options.output {
        Some(dir) => {
            fs::create_dir_all(dir)
                .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
            for (file, text) in &rendered {
                let name = file
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("module");
                let target = dir.join(format!("{name}.{extension}"));
                fs::write(&target, text)
                    .map_err(|err| format!("cannot write {}: {err}", target.display()))?;
                println!("wrote {}", target.display());
            }
        }
        None => {
            for (_, text) in &rendered {
                println!("{text}");
            }
        }
    }
    Ok(0)
}

fn run_dap(paths: &[String], options: &Options) -> Result<u8, String> {
    let source = match paths.len() {
        0 => None,
        1 => Some(PathBuf::from(&paths[0])),
        _ => return Err("dap expects at most one source file".to_string()),
    };
    if let Some(path) = &source {
        if !path.is_file() {
            return Err(format!("not a source file: {}", path.display()));
        }
    }
    dap::run(&dap::DapOptions {
        source,
        program_args: options.program_args.clone(),
    })
}

// ---------------------------------------------------------------------------
// M10/M11: dynamic-library commands
// ---------------------------------------------------------------------------

struct LibProject {
    manifest_path: PathBuf,
    manifest_dir: PathBuf,
    manifest: abi::Manifest,
    source_path: PathBuf,
    source: String,
    program: crate::ast::Program,
    table: TypeTable,
    exports: Vec<abi::ExportInfo>,
    structs: Vec<abi::StructLayout>,
}

fn default_manifest(options: &Options) -> PathBuf {
    options
        .manifest
        .clone()
        .unwrap_or_else(|| PathBuf::from("tess.toml"))
}

fn load_lib_project(options: &Options) -> Result<(LibProject, Vec<abi::AbiDiagnostic>), String> {
    let manifest_path = default_manifest(options);
    let manifest_display = manifest_path.to_string_lossy().to_string();
    if !manifest_path.is_file() {
        return Err(format!(
            "manifest not found: {manifest_display} (pass --manifest <path>)"
        ));
    }
    let manifest_source = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("cannot read {manifest_display}: {err}"))?;
    let (manifest, mut diagnostics) = abi::parse_manifest(&manifest_source, &manifest_display);
    let manifest = manifest.unwrap_or(abi::Manifest {
        package_name: None,
        package_version: None,
        lib: None,
        plugins: Vec::new(),
    });
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let Some(lib) = manifest.lib.clone() else {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: crate::diagnostic::Diagnostic::error(
                "E9006",
                "missing `[lib]` section",
                crate::span::Span::default(),
            ),
            file: manifest_display,
            source: manifest_source,
        });
        let empty = crate::ast::Program {
            decls: Vec::new(),
            span: crate::span::Span::default(),
        };
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir: manifest_dir.clone(),
                manifest,
                source_path: manifest_dir.join("missing.tess"),
                source: String::new(),
                program: empty,
                table: TypeTable::default(),
                exports: Vec::new(),
                structs: Vec::new(),
            },
            diagnostics,
        ));
    };

    let Some(source_path) = abi::root_path(&manifest_dir, &lib) else {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: crate::diagnostic::Diagnostic::error(
                "E9006",
                format!(
                    "`[lib] root` not found: {}",
                    lib.root.clone().unwrap_or_default()
                ),
                crate::span::Span::default(),
            ),
            file: manifest_display,
            source: manifest_source,
        });
        let empty = crate::ast::Program {
            decls: Vec::new(),
            span: crate::span::Span::default(),
        };
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir: manifest_dir.clone(),
                manifest,
                source_path: manifest_dir.join("missing.tess"),
                source: String::new(),
                program: empty,
                table: TypeTable::default(),
                exports: Vec::new(),
                structs: Vec::new(),
            },
            diagnostics,
        ));
    };

    let source_display = source_path.to_string_lossy().to_string();
    let source = fs::read_to_string(&source_path)
        .map_err(|err| format!("cannot read {source_display}: {err}"))?;
    let (outcome, table) = crate::check_source_typed(&source);
    for diagnostic in &outcome.diagnostics {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: diagnostic.clone(),
            file: source_display.clone(),
            source: source.clone(),
        });
    }
    if crate::has_errors(&outcome) {
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir,
                manifest,
                source_path,
                source,
                program: outcome.program,
                table,
                exports: Vec::new(),
                structs: Vec::new(),
            },
            diagnostics,
        ));
    }

    let (exports, structs, mut signature_diagnostics) = abi::validate_lib(
        &manifest,
        &outcome.program,
        &manifest_display,
        &manifest_source,
        &source_display,
        &source,
    );
    diagnostics.append(&mut signature_diagnostics);

    Ok((
        LibProject {
            manifest_path,
            manifest_dir,
            manifest,
            source_path,
            source,
            program: outcome.program,
            table,
            exports,
            structs,
        },
        diagnostics,
    ))
}

fn print_abi_diagnostics(diagnostics: &[abi::AbiDiagnostic], json: bool) -> usize {
    let mut errors = 0usize;
    for diagnostic in diagnostics {
        if matches!(diagnostic.diagnostic.severity, Severity::Error) {
            errors += 1;
        }
        print_diagnostics(
            std::slice::from_ref(&diagnostic.diagnostic),
            &diagnostic.file,
            &diagnostic.source,
            json,
        );
    }
    errors
}

fn run_check_lib(options: &Options) -> Result<u8, String> {
    let (project, diagnostics) = load_lib_project(options)?;
    let errors = print_abi_diagnostics(&diagnostics, options.json);
    let _ = project.manifest_path;
    if errors > 0 {
        return Ok(1);
    }
    if !options.json {
        println!("checked 1 lib file(s): no errors");
    }
    Ok(0)
}

fn library_extension() -> &'static str {
    if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

fn run_build_lib(options: &Options) -> Result<u8, String> {
    let (project, diagnostics) = load_lib_project(options)?;
    let errors = print_abi_diagnostics(&diagnostics, options.json);
    if errors > 0 {
        return Ok(1);
    }

    let artifacts = abi::generate_artifacts(
        &project.manifest,
        project.exports.clone(),
        project.structs.clone(),
    );
    let dist_root = options
        .output
        .clone()
        .unwrap_or_else(|| project.manifest_dir.join("dist"));
    let lib_dir = dist_root.join(&artifacts.package_name);
    fs::create_dir_all(&lib_dir)
        .map_err(|err| format!("cannot create {}: {err}", lib_dir.display()))?;

    let abi_header_path = dist_root.join("tess_abi.h");
    let header_path = lib_dir.join(&artifacts.header_file_name);
    let manifest_json_path = lib_dir.join(&artifacts.manifest_file_name);
    fs::write(&abi_header_path, &artifacts.abi_header)
        .map_err(|err| format!("cannot write {}: {err}", abi_header_path.display()))?;
    fs::write(&header_path, &artifacts.header)
        .map_err(|err| format!("cannot write {}: {err}", header_path.display()))?;
    fs::write(&manifest_json_path, &artifacts.manifest_json)
        .map_err(|err| format!("cannot write {}: {err}", manifest_json_path.display()))?;

    let lib_path = lib_dir.join(format!(
        "{}.{}",
        artifacts.package_name,
        library_extension()
    ));

    let codegen_options = CodegenOptions {
        debug: options.debug,
        json_errors: options.json_errors,
        source_file: project.source_path.to_string_lossy().to_string(),
        link_args: options.link_args.clone(),
        cdylib: true,
    };

    if options.llvm_only {
        let ir = codegen::generate_library_ir(
            &project.program,
            &artifacts.package_name,
            &project.table,
            &codegen_options,
        )
        .map_err(|diagnostics| {
            let source = &project.source;
            let display = project.source_path.to_string_lossy().to_string();
            print_diagnostics(&diagnostics, &display, source, options.json);
            "code generation failed".to_string()
        })?;
        let ll_path = lib_path.with_extension("ll");
        fs::write(&ll_path, ir)
            .map_err(|err| format!("cannot write {}: {err}", ll_path.display()))?;
        println!("emitted {}", ll_path.display());
        return Ok(0);
    }

    match codegen::build_shared_library_typed_with(
        &project.program,
        &project.table,
        &project.source_path,
        &lib_path,
        options.emit_llvm,
        &codegen_options,
        &artifacts.export_c,
        &artifacts.info_c,
    ) {
        Ok(output) => {
            println!("built {}", output.display());
            println!("emitted {}", header_path.display());
            println!("emitted {}", manifest_json_path.display());
            Ok(0)
        }
        Err(BuildError::Diagnostics(diagnostics)) => {
            print_diagnostics(
                &diagnostics,
                &project.source_path.to_string_lossy(),
                &project.source,
                options.json,
            );
            Ok(1)
        }
        Err(BuildError::Message(message)) => Err(message),
    }
}

fn run_abi(paths: &[String], options: &Options) -> Result<u8, String> {
    let Some(action) = paths.first() else {
        return Err("usage: tessc abi <verify|diff> <file>...".to_string());
    };
    match action.as_str() {
        "verify" => {
            let Some(file) = paths.get(1) else {
                return Err("usage: tessc abi verify <file.tessabi.json>".to_string());
            };
            if options.library.is_some() {
                eprintln!(
                    "tessc: abi verify: `--library` cross-checks require the M12 loader; only manifest verification is available in v0.3 M10"
                );
                return Ok(2);
            }
            let text =
                fs::read_to_string(file).map_err(|err| format!("cannot read {file}: {err}"))?;
            let outcome = abi::verify_manifest_json(&text);
            if outcome.ok {
                println!("{}", outcome.message);
                Ok(0)
            } else {
                eprintln!("abi verify: {}", outcome.message);
                Ok(1)
            }
        }
        "diff" => {
            if paths.len() != 3 {
                return Err("usage: tessc abi diff <a.json> <b.json>".to_string());
            }
            let left = fs::read_to_string(&paths[1])
                .map_err(|err| format!("cannot read {}: {err}", paths[1]))?;
            let right = fs::read_to_string(&paths[2])
                .map_err(|err| format!("cannot read {}: {err}", paths[2]))?;
            match abi::diff_manifests(&left, &right) {
                Ok(outcome) if outcome.differences.is_empty() => {
                    println!("no differences");
                    Ok(0)
                }
                Ok(outcome) => {
                    for difference in outcome.differences {
                        println!("{difference}");
                    }
                    Ok(1)
                }
                Err(message) => {
                    eprintln!("abi diff: {message}");
                    Ok(2)
                }
            }
        }
        other => Err(format!(
            "unknown abi action `{other}` (expected `verify` or `diff`)"
        )),
    }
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
        "tessc {VERSION} — Tess compiler (M0-M11)
         
         Usage:
           tessc check [--diagnostics=json|human] [--syntax-only] <file-or-directory>...
           tessc build [-o <output>] [--link-arg <arg>]... [--emit-llvm] [--debug] [--json-errors] <file.tess>
           tessc run [--debug] [--json-errors] <file.tess> [-- <program args>...]
           tessc test [--format=tap|json] [--emit-llvm] <file-or-directory>...
           tessc fmt [--check] <file-or-directory>...
           tessc doc [--format=md|html] [-o <dir>] <file-or-directory>...
           tessc dap [<file.tess>] [-- <program args>...]
           tessc check --lib [--manifest <path>]
           tessc build --lib [--manifest <path>] [-o <dir>] [--emit-llvm] [--llvm-only]
           tessc abi verify <file.tessabi.json> [--library <path>]
           tessc abi diff <a.json> <b.json>

         Options:
           -h, --help              Print this help
           -V, --version           Print version
           --diagnostics=json      Emit diagnostics as JSON Lines (§7.3)
           --diagnostics=human     Emit human-readable diagnostics (default)
           --syntax-only           Only lex and parse (skip M1 semantic checks)
           -o, --output <path>     Output path for `build` or output directory for `doc`
           --link-arg <arg>        Extra argument for the `clang` link step (repeatable)
           --emit-llvm             Also write the generated LLVM IR (`.ll`)
           --debug                 Emit DWARF line tables and compile at -O0
           --json-errors           Report runtime panics as JSON Lines (§7.3)
           --check                 `fmt`: report files that would change, exit 1
           --format=tap|json       Test report format (default tap)
           --format=md|html        Documentation format for `doc` (default md)
           --lib                    Build/check a cdylib from `tess.toml`
           --manifest <path>        Manifest path for `--lib` (default `tess.toml`)
           --llvm-only              `build --lib`: write the `.ll` only
           --library <path>         `abi verify`: cross-check a loaded library (M12)
"
    );
}
