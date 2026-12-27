//! M23C integration tests: builtin std runtime mappings and the bootstrap
//! `build`/`run` wiring through `tess-link` (first M23C slice).
//!
//! The reference compiler must be able to build the whole `compiler-tess`
//! module graph through the self-developed MIR/assembler/object/link path
//! (no `as`/`cc`, empty `PATH`), and the resulting binary must accept its own
//! source graph with zero diagnostics. The same binary then builds a small
//! fixture by writing its own object and invoking `tess-link` with the
//! prebuilt runtime archive, and the linked executable must run.

#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "support/memguard.rs"]
mod memguard;

/// Hard cap for every compiler child: usable memory after the 20% system
/// reserve. Falls back to 1 GiB when the OS refuses to report memory.
fn memory_cap_mb() -> u64 {
    memguard::memory_budget_mb().unwrap_or(1024)
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-m23c-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessrc() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    // The self-hosted path must not need external assemblers or compilers.
    command.env("PATH", "");
    command
}

fn runtime_archive() -> PathBuf {
    repo_root()
        .join("runtime")
        .join("prebuilt")
        .join("x86_64-unknown-linux-gnu")
        .join("libtessrt.a")
}

/// Build `compiler-tess` once per test binary with the reference compiler.
fn bootstrap_compiler() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = temp_dir("bootstrap");
        let output = dir.join("tessc");
        let entry = repo_root()
            .join("compiler-tess")
            .join("src")
            .join("90_main.tess");
        let mut command = tessrc();
        command.arg("build").arg("-o").arg(&output).arg(&entry);
        let result = memguard::output_limited(&mut command, memory_cap_mb())
            .expect("run tessrc build");
        assert!(
            result.status.success(),
            "bootstrap build failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        // Building the bootstrap also refreshes the runtime archive; make
        // sure it exists for the self-hosted link test.
        let mut command = tessrc();
        command.arg("build-runtime");
        let result = memguard::output_limited(&mut command, memory_cap_mb())
            .expect("run tessrc build-runtime");
        assert!(
            result.status.success(),
            "runtime build failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        output
    })
}

#[test]
fn bootstrap_self_check_has_no_diagnostics() {
    let compiler = bootstrap_compiler();
    let entry = repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess");
    let output = Command::new(compiler)
        .arg("--diag-digest")
        .arg(&entry)
        .output()
        .expect("run bootstrap self-check");
    assert!(
        output.status.success(),
        "bootstrap self-check failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "unexpected diagnostics:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn self_hosted_build_links_and_runs() {
    let compiler = bootstrap_compiler();
    let archive = runtime_archive();
    assert!(archive.is_file(), "runtime archive missing: {}", archive.display());
    let dir = temp_dir("selfhost");
    let app = dir.join("hello");
    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("ok")
        .join("hello.tess");

    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", &archive)
        .output()
        .expect("run self-hosted build");
    assert!(
        build.status.success(),
        "self-hosted build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&app).output().expect("run built executable");
    assert!(run.status.success(), "built executable failed");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "Hello, Tess!",
        "unexpected program output"
    );
}

#[test]
fn logical_operators_short_circuit() {
    let dir = temp_dir("short-circuit");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   var arr: [Int] = [];\n\
         \x20   arr.push(7);\n\
         \x20   var index: Int = 0 - 1;\n\
         \x20   if (index >= 0 && arr[index] > 0) {\n\
         \x20       print(\"bad\\n\");\n\
         \x20   } else {\n\
         \x20       print(\"ok\\n\");\n\
         \x20   }\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write fixture");

    let app = dir.join("app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .output()
        .expect("build fixture");
    assert!(
        build.status.success(),
        "fixture build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&app).output().expect("run fixture");
    assert!(
        run.status.success(),
        "short-circuit fixture panicked: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "ok\n");
}

#[test]
fn builtin_std_cli_path_and_string_run() {
    let dir = temp_dir("std");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        "import std::path;\n\
         import std::string;\n\n\
         fn main() -> Unit {\n\
         \x20   print(path::join(\"a\", \"b\") + \"\\n\");\n\
         \x20   print(path::basename(\"/x/y.tess\") + \"\\n\");\n\
         \x20   print(path::dirname(\"/x/y.tess\") + \"\\n\");\n\
         \x20   print(string::byte_slice(\"hello\", 1, 3) + \"\\n\");\n\
         \x20   print(string::byte_find(\"hello\", \"ll\").to_string() + \"\\n\");\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write fixture");

    let app = dir.join("app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .output()
        .expect("build fixture");
    assert!(
        build.status.success(),
        "fixture build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&app).output().expect("run fixture");
    assert!(run.status.success(), "fixture failed");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "a/b\ny.tess\n/x\nel\n2\n"
    );
}

// ---------------------------------------------------------------------------
// M23C second slice: bootstrap `test` mode
// ---------------------------------------------------------------------------

fn test_fixture(name: &str) -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("test")
        .join(name)
}

fn build_driver(driver: &str, output: &Path) {
    let path = repo_root()
        .join("compiler-tess")
        .join("tests")
        .join(driver);
    let mut command = tessrc();
    command.arg("build").arg("-o").arg(output).arg(&path);
    let result = memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run tessrc build");
    assert!(
        result.status.success(),
        "driver build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn run_driver(driver: &Path) -> String {
    let output = Command::new(driver).output().expect("run driver");
    assert!(
        output.status.success(),
        "driver failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 stdout")
}

/// Reference test-mode assembly through the library API (`lower_test_program`
/// + `emit_test_program`), which is the exact chain `tessrc test` uses.
fn reference_test_asm(source: &str, target: &str) -> String {
    let (outcome, table) = tessrc::check_source_typed(source);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program = tessrc::lower::lower_test_program(&outcome.program, &table, target)
        .expect("reference test lowering succeeds");
    let test_count = outcome
        .program
        .decls
        .iter()
        .filter(|decl| matches!(decl, tessrc::ast::Decl::Test(_)))
        .count();
    tessrc::backend::x86_64::emit_test_program_with_source(&program, false, test_count, "ok.tess")
        .expect("reference test emission succeeds")
}

fn bootstrap_test_command(tess: &Path) -> Command {
    let mut command = Command::new(tess);
    command.env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"));
    command.env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    command
}

#[test]
fn bootstrap_test_asm_matches_reference() {
    let dir = temp_dir("test-asm");
    let driver = dir.join("driver");
    build_driver("m23c_test_driver.tess", &driver);
    let actual = run_driver(&driver);

    let source = fs::read_to_string(test_fixture("ok.tess")).expect("read ok.tess");
    let expected = reference_test_asm(&source, "x86_64-unknown-linux-gnu");
    assert_eq!(actual, expected, "bootstrap test assembly differs");
}

#[test]
fn bootstrap_test_asm_win64_matches_reference() {
    let dir = temp_dir("test-asm-win64");
    let driver = dir.join("driver");
    build_driver("m23c_test_driver_win64.tess", &driver);
    let actual = run_driver(&driver);

    let source = fs::read_to_string(test_fixture("ok.tess")).expect("read ok.tess");
    let expected = reference_test_asm(&source, "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "bootstrap Win64 test assembly differs");
}

#[test]
fn bootstrap_test_asm_is_deterministic() {
    let dir = temp_dir("test-deterministic");
    let driver = dir.join("driver");
    build_driver("m23c_test_driver.tess", &driver);
    let first = run_driver(&driver);
    let second = run_driver(&driver);
    assert_eq!(first, second, "bootstrap test assembly is not deterministic");
}

#[test]
fn bootstrap_test_tap_matches_reference() {
    let compiler = bootstrap_compiler();
    let fixture = test_fixture("ok.tess");

    let boot = bootstrap_test_command(compiler)
        .arg("test")
        .arg(&fixture)
        .output()
        .expect("run bootstrap test");
    let reference = tessrc()
        .arg("test")
        .arg(&fixture)
        .output()
        .expect("run tessrc test");

    assert_eq!(
        String::from_utf8_lossy(&boot.stdout),
        String::from_utf8_lossy(&reference.stdout),
        "bootstrap TAP output differs"
    );
    assert_eq!(boot.status.code(), reference.status.code());
    assert!(boot.status.success(), "bootstrap test suite failed");
}

#[test]
fn bootstrap_test_failure_reports_and_continues() {
    let compiler = bootstrap_compiler();
    let fixture = test_fixture("fail.tess");

    let boot = bootstrap_test_command(compiler)
        .arg("test")
        .arg(&fixture)
        .output()
        .expect("run bootstrap test");
    let reference = tessrc()
        .arg("test")
        .arg(&fixture)
        .output()
        .expect("run tessrc test");

    assert_eq!(boot.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&boot.stdout),
        String::from_utf8_lossy(&reference.stdout),
        "bootstrap failing TAP output differs"
    );
    let stdout = String::from_utf8_lossy(&boot.stdout);
    assert!(stdout.contains("ok 1 - adds"));
    assert!(stdout.contains("not ok 2 - fails"));
    assert!(stdout.contains("ok 3 - again"), "third case must still run");
}

#[test]
fn bootstrap_test_selector_rejects_unknown_case() {
    let dir = temp_dir("test-selector");
    let driver = dir.join("driver");
    build_driver("m23c_test_driver.tess", &driver);
    let assembly = run_driver(&driver);

    let object = tessrc::asm::assemble(&assembly, tessrc::obj::ObjectFormat::Elf64)
        .expect("assemble bootstrap test assembly");
    let object_path = dir.join("tests.o");
    fs::write(&object_path, object.write().expect("write object")).expect("write object");

    let executable = dir.join("tests");
    let link = Command::new(env!("CARGO_BIN_EXE_tess-link"))
        .arg("-o")
        .arg(&executable)
        .arg(&object_path)
        .arg(runtime_archive())
        .output()
        .expect("run tess-link");
    assert!(
        link.status.success(),
        "test link failed:\n{}",
        String::from_utf8_lossy(&link.stderr)
    );

    let missing = Command::new(&executable).output().expect("run without selector");
    assert_eq!(missing.status.code(), Some(2), "missing selector must exit 2");

    let out_of_range = Command::new(&executable)
        .arg("99")
        .output()
        .expect("run with out-of-range selector");
    assert_eq!(
        out_of_range.status.code(),
        Some(2),
        "out-of-range selector must exit 2"
    );

    for case in ["0", "1"] {
        let run = Command::new(&executable)
            .arg(case)
            .output()
            .expect("run valid case");
        assert!(
            run.status.success(),
            "case {case} failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

// ---------------------------------------------------------------------------
// M23C third slice: unsafe builtins and bootstrap `build-runtime`
// ---------------------------------------------------------------------------

/// Build the runtime archive once per test binary with the bootstrap compiler.
fn bootstrap_runtime_archive() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let compiler = bootstrap_compiler();
        let dir = temp_dir("bootstrap-runtime");
        let archive = dir.join("libtessrt.a");
        let result = Command::new(compiler)
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive)
            .env("PATH", "")
            .env("TESS_RUNTIME_DIR", repo_root().join("runtime"))
            .output()
            .expect("run bootstrap build-runtime");
        assert!(
            result.status.success(),
            "bootstrap build-runtime failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        archive
    })
}

#[test]
fn bootstrap_build_runtime_is_deterministic_and_complete() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("rt-determinism");
    let first_dir = dir.join("first");
    let second_dir = dir.join("second");
    fs::create_dir_all(&first_dir).expect("create first dir");
    fs::create_dir_all(&second_dir).expect("create second dir");
    let first = first_dir.join("libtessrt.a");
    let second = second_dir.join("libtessrt.a");
    for output in [&first, &second] {
        let result = Command::new(compiler)
            .arg("build-runtime")
            .arg("-o")
            .arg(output)
            .env("PATH", "")
            .env("TESS_RUNTIME_DIR", repo_root().join("runtime"))
            .output()
            .expect("run bootstrap build-runtime");
        assert!(
            result.status.success(),
            "bootstrap build-runtime failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let first_bytes = fs::read(&first).expect("read first archive");
    let second_bytes = fs::read(&second).expect("read second archive");
    assert_eq!(first_bytes, second_bytes, "build-runtime output must be deterministic");

    let members = tessrc::obj::archive::read_archive(&first_bytes).expect("parse archive");
    let mut names: Vec<String> = members.iter().map(|member| member.name.clone()).collect();
    names.sort();
    let expected: Vec<String> = [
        "array.o",
        "cli.o",
        "dynlib.o",
        "ffi.o",
        "ffi_guard.o",
        "format.o",
        "fs.o",
        "io.o",
        "json.o",
        "map.o",
        "mem.o",
        "panic.o",
        "path.o",
        "plugin.o",
        "plugin_os.o",
        "process.o",
        "shim.o",
        "start.o",
        "string.o",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    assert_eq!(names, expected, "unexpected runtime archive members");
    for member in &members {
        assert!(
            member.data.starts_with(b"\x7fELF"),
            "member {} is not an ELF object",
            member.name
        );
        tessrc::obj::ObjectFile::parse(&member.data)
            .unwrap_or_else(|error| panic!("member {} does not parse: {error}", member.name));
    }
}

#[test]
fn bootstrap_program_runs_with_bootstrap_runtime() {
    let compiler = bootstrap_compiler();
    let archive = bootstrap_runtime_archive();
    let dir = temp_dir("bootstrap-runtime-run");

    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   print(\"hello runtime\\n\");\n\
         \x20   var i: Int = 0;\n\
         \x20   while (i < 3) {\n\
         \x20       print(\"x\");\n\
         \x20       i = i + 1;\n\
         \x20   }\n\
         \x20   print(\"\\n\");\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write fixture");
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", archive)
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&app).output().expect("run fixture");
    assert!(run.status.success(), "fixture failed");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "hello runtime\nxxx\n");

    // `panic` formats its location/number through the rebuilt format module.
    let panic_source = dir.join("panic.tess");
    fs::write(
        &panic_source,
        "fn main() -> Unit {\n\
         \x20   print(\"before\\n\");\n\
         \x20   panic(\"boom\");\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write panic fixture");
    let panic_app = dir.join("panic-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&panic_app)
        .arg(&panic_source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", archive)
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "panic fixture build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&panic_app).output().expect("run panic fixture");
    assert_eq!(run.status.code(), Some(1), "panic must exit 1");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("panic[R1003]: boom"),
        "unexpected panic output: {stderr}"
    );
}

#[test]
fn unsafe_builtin_outside_unsafe_is_rejected() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unsafe-gate");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let value: Int = load_i64(0);\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write fixture");
    let result = Command::new(compiler)
        .arg("check")
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap check");
    assert_eq!(result.status.code(), Some(1), "unsafe builtin must fail the build");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("E4008"),
        "expected E4008 for unsafe builtin outside `unsafe`, got: {stderr}"
    );
}

#[test]
fn build_runtime_rejects_unknown_target() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("rt-target");
    let output = dir.join("tessrt.lib");
    let result = Command::new(compiler)
        .arg("build-runtime")
        .arg("--target")
        .arg("aarch64-apple-darwin")
        .arg("-o")
        .arg(&output)
        .env("PATH", "")
        .env("TESS_RUNTIME_DIR", repo_root().join("runtime"))
        .output()
        .expect("run bootstrap build-runtime");
    assert_eq!(result.status.code(), Some(2), "unknown target must exit 2");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("E4020"),
        "expected E4020 for unknown target, got: {stderr}"
    );
    assert!(!output.exists(), "no archive must be written on failure");
}

// ---------------------------------------------------------------------------
// M23C fourth slice: `format`, range `for` and character literals
// ---------------------------------------------------------------------------

fn emit_mir_with(compiler: &Path, source: &Path, dir: &Path, stem: &str) -> String {
    let output = dir.join(stem);
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .env("PATH", "")
        .output()
        .expect("run --emit-mir");
    assert!(
        result.status.success(),
        "--emit-mir failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read_to_string(output.with_extension("mir")).expect("read emitted MIR")
}

fn emit_asm_with(compiler: &Path, source: &Path, dir: &Path, stem: &str) -> String {
    let output = dir.join(stem);
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-asm")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .env("PATH", "")
        .output()
        .expect("run --emit-asm");
    assert!(
        result.status.success(),
        "--emit-asm failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read_to_string(output.with_extension("s")).expect("read emitted assembly")
}

fn emit_obj_with(compiler: &Path, source: &Path, dir: &Path, stem: &str) -> Vec<u8> {
    let output = dir.join(stem);
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .env("PATH", "")
        .output()
        .expect("run --emit-obj");
    assert!(
        result.status.success(),
        "--emit-obj failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(output.with_extension("o")).expect("read emitted object")
}

fn reference_asm(source: &Path) -> String {
    let text = fs::read_to_string(source).expect("read fixture source");
    let (outcome, table) = tessrc::check_source_typed(&text);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program = tessrc::lower::lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
        .expect("reference lowering succeeds");
    // v0.5 M24 fourth slice: CLI builds carry panic instrumentation, so the
    // expectation must use the same instrumented emitter and source name.
    let source_file = source
        .file_name()
        .expect("fixture file name")
        .to_string_lossy();
    tessrc::backend::x86_64::emit_program_with_source(&program, false, &source_file)
        .expect("reference emission succeeds")
}

fn basics_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run")
        .join("m7")
        .join("basics.tess")
}

fn arrays_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arrays.tess")
}

/// Reference assembly for an arbitrary target through the library API. The
/// `tessrc` CLI only builds for the host, so Win64 expectations come from the
/// same frontend/lowering/backend chain the CLI uses (M23C fifth slice).
fn reference_asm_for_target(source: &Path, target: &str) -> String {
    let text = fs::read_to_string(source).expect("read fixture source");
    let (outcome, table) = tessrc::check_source_typed(&text);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program = tessrc::lower::lower_program(&outcome.program, &table, target)
        .expect("reference lowering succeeds");
    tessrc::backend::x86_64::emit_program_with_source(&program, false, "fixture.tess")
        .expect("reference emission succeeds")
}

fn build_and_run_bootstrap(compiler: &Path, source: &Path, app: &Path) -> String {
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(app)
        .arg(source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(app).output().expect("run built executable");
    assert!(
        run.status.success(),
        "built executable failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).expect("utf-8 stdout")
}

#[test]
fn bootstrap_format_range_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("format-range-mir");
    let source = basics_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for format/range fixture");
}

#[test]
fn bootstrap_format_range_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("format-range-asm");
    let source = basics_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for format/range fixture");
}

#[test]
fn bootstrap_format_range_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("format-range-run");
    let source = basics_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "5 13\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_char_literal_matches_and_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("char-literal");
    let source = dir.join("char.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let a: Char = 'a';\n\
         \x20   let nl: Char = '\\n';\n\
         \x20   print(format(\"{}{}\", a, nl));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write char fixture");

    let actual_mir = emit_mir_with(compiler, &source, &dir, "boot");
    let expected_mir = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual_mir, expected_mir, "bootstrap MIR differs for char fixture");

    let actual_asm = emit_asm_with(compiler, &source, &dir, "boot-asm");
    let expected_asm = reference_asm(&source);
    assert_eq!(actual_asm, expected_asm, "bootstrap assembly differs for char fixture");

    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "a\n");
}

#[test]
fn bootstrap_format_range_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("format-range-deterministic");
    let source = basics_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_array_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mir");
    let source = arrays_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for array fixture");
}

#[test]
fn bootstrap_array_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-asm");
    let source = arrays_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for array fixture");
}

#[test]
fn bootstrap_array_win64_asm_matches_reference() {
    let dir = temp_dir("array-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_arrays_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&arrays_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "bootstrap Win64 assembly differs for array fixture");
}

#[test]
fn bootstrap_array_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-run");
    let output = build_and_run_bootstrap(compiler, &arrays_fixture(), &dir.join("app"));
    assert_eq!(output, "80 3 true b 10\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(arrays_fixture())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_compound_array_index_fixed_array_fails_closed() {
    // Fixed-size array annotations (`[Int; N]`) are still unsupported, so a
    // compound index assignment on one remains failed closed even though the
    // dynamic-array form is now lowered.
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-neg");
    let source = dir.join("fixed_index_assign.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   var ys: [Int; 3] = [7; 3];\n\
         \x20   ys[0] += 1;\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write negative fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(
        !result.status.success(),
        "fixed-size compound index assignment must fail closed"
    );
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("o").exists(),
        "failed lowering must not leave a partial object"
    );
}

#[test]
fn bootstrap_fixed_array_annotation_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-fixed-neg");
    let source = dir.join("fixed_annotation.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let ys: [Int; 3] = [7; 3];\n\
         \x20   print(format(\"{}\\n\", ys[0]));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write fixed-array fixture");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(dir.join("neg"))
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "fixed array annotation must fail closed");
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
}

#[test]
fn bootstrap_array_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-deterministic");
    let source = arrays_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C sixth slice: struct literals, field reads and field assignment
// ---------------------------------------------------------------------------

fn structs_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("structs.tess")
}

#[test]
fn bootstrap_struct_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-mir");
    let source = structs_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for struct fixture");
}

#[test]
fn bootstrap_struct_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-asm");
    let source = structs_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for struct fixture");
}

#[test]
fn bootstrap_struct_win64_asm_matches_reference() {
    let dir = temp_dir("struct-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_structs_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&structs_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "bootstrap Win64 assembly differs for struct fixture");
}

#[test]
fn bootstrap_struct_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-run");
    let source = structs_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "3 4 5 7 9\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_struct_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-deterministic");
    let source = structs_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C seventh slice: user enums and `match`
// ---------------------------------------------------------------------------

fn enums_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("enums.tess")
}

#[test]
fn bootstrap_enum_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-mir");
    let source = enums_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for enum fixture");
}

#[test]
fn bootstrap_enum_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-asm");
    let source = enums_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for enum fixture");
}

#[test]
fn bootstrap_enum_win64_asm_matches_reference() {
    let dir = temp_dir("enum-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_enums_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&enums_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "bootstrap Win64 assembly differs for enum fixture");
}

#[test]
fn bootstrap_enum_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-run");
    let source = enums_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "5 23 0 7\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_enum_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-deterministic");
    let source = enums_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_nested_generic_enum_payload_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-generic-nested-neg");
    let source = dir.join("nested_generic_enum.tess");
    // Annotated and inferred generic enum construction is supported,
    // including nested generic payload patterns (`[T]`, M23C 124th slice),
    // but a nested payload that leaves another generic parameter unbound must
    // fail closed instead of guessing the type arguments.
    fs::write(
        &source,
        "enum Grid<T, U> {\n    Row([T]),\n}\n\nfn main() -> Unit {\n\
         \x20   let grid = Grid::Row([1, 2]);\n\
         \x20   print(\"ok\\n\");\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write nested generic enum fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(
        !result.status.success(),
        "nested generic enum payload must fail closed"
    );
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C twenty-fourth slice: nested match payload patterns
// ---------------------------------------------------------------------------

fn nested_enum_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_enum.tess")
}

#[test]
fn bootstrap_nested_enum_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-enum-mir");
    let source = nested_enum_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for nested enum fixture");
}

#[test]
fn bootstrap_nested_enum_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-enum-asm");
    let source = nested_enum_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for nested enum fixture");
}

#[test]
fn bootstrap_nested_enum_win64_asm_matches_reference() {
    let dir = temp_dir("nested-enum-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_nested_enum_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&nested_enum_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "bootstrap Win64 assembly differs for nested enum fixture");
}

#[test]
fn bootstrap_nested_enum_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-enum-run");
    let source = nested_enum_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "yes 3\nempty\npair 4 5\nname x\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_nested_enum_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-enum-deterministic");
    let source = nested_enum_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_nested_literal_pattern_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("enum-nested-neg");
    let source = dir.join("nested_pattern.tess");
    fs::write(
        &source,
        "enum Inner {\n    A(Int),\n}\n\nenum Outer {\n    B(Inner),\n}\n\n\
         fn main() -> Unit {\n\
         \x20   let item = Outer::B(Inner::A(3));\n\
         \x20   match (item) {\n\
         \x20       case B(A(0)) => {\n\
         \x20           print(\"zero\\n\");\n\
         \x20       }\n\
         \x20       case B(_) => {\n\
         \x20           print(\"x\\n\");\n\
         \x20       }\n\
         \x20   }\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write nested pattern fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "nested literal pattern must fail closed");
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C twenty-fifth slice: Float32 literals and Int<->Char casts
// ---------------------------------------------------------------------------

fn float_char_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("float_char.tess")
}

#[test]
fn bootstrap_float_char_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("float-char-mir");
    let source = float_char_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for the float/char fixture");
}

#[test]
fn bootstrap_float_char_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("float-char-asm");
    let source = float_char_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the float/char fixture"
    );
}

#[test]
fn bootstrap_float_char_win64_asm_matches_reference() {
    let dir = temp_dir("float-char-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_float_char_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&float_char_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the float/char fixture"
    );
}

#[test]
fn bootstrap_float_char_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("float-char-run");
    let source = float_char_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(
        output,
        "sum=8 ratio=2.25 neg=-3.5\nf32=1.5 2.5 f64=1.25\nstr=1.5 2.5\nch=A next=B code=65 upper=B\nmatch=B\n"
    );

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_float_char_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("float-char-deterministic");
    let source = float_char_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// M23C eighth slice: built-in Option/Result construction, `some`/`none`
// matching and `?` propagation
// ---------------------------------------------------------------------------

fn option_result_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result.tess")
}

#[test]
fn bootstrap_option_result_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-mir");
    let source = option_result_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for Option/Result fixture");
}

#[test]
fn bootstrap_option_result_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-asm");
    let source = option_result_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for Option/Result fixture");
}

#[test]
fn bootstrap_option_result_win64_asm_matches_reference() {
    let dir = temp_dir("option-result-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_option_result_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&option_result_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for Option/Result fixture"
    );
}

#[test]
fn bootstrap_option_result_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-run");
    let source = option_result_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "value=42\n8 0 18\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_option_result_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-deterministic");
    let source = option_result_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_option_try_in_unit_function_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-try-neg");
    let source = dir.join("try_unit.tess");
    fs::write(
        &source,
        "fn pick(value: Int) -> Option<Int> {\n\
         \x20   return some(value);\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let x = pick(1)?;\n\
         \x20   print(format(\"{}\\n\", x));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write unit try fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "`?` in a Unit function must fail closed");
    assert_eq!(result.status.code(), Some(1), "diagnostics exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("`?`"), "expected a `?` diagnostic, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

#[test]
fn bootstrap_nested_option_pattern_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-nested-neg");
    let source = dir.join("nested_option.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let o: Option<Option<Int>> = some(some(1));\n\
         \x20   match (o) {\n\
         \x20       case some(some(v)) => {\n\
         \x20           print(format(\"{}\\n\", v));\n\
         \x20       }\n\
         \x20       case some(none) => {\n\
         \x20           print(\"inner none\\n\");\n\
         \x20       }\n\
         \x20       case none => {\n\
         \x20           print(\"outer none\\n\");\n\
         \x20       }\n\
         \x20   }\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write nested option fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "nested Option pattern must fail closed");
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C twelfth slice: built-in Option/Result methods
// (is_some/is_none/is_ok/is_err/unwrap/unwrap_err)
// ---------------------------------------------------------------------------

fn option_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_methods.tess")
}

#[test]
fn bootstrap_option_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-methods-mir");
    let source = option_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for Option/Result methods fixture");
}

#[test]
fn bootstrap_option_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-methods-asm");
    let source = option_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for Option/Result methods fixture");
}

#[test]
fn bootstrap_option_methods_win64_asm_matches_reference() {
    let dir = temp_dir("option-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_option_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&option_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for Option/Result methods fixture"
    );
}

#[test]
fn bootstrap_option_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-methods-run");
    let source = option_methods_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "true false true\n5\ntrue false true\n7 4\nhi\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_option_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-methods-deterministic");
    let source = option_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_option_unwrap_or_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-unwrap-or-neg");
    let source = dir.join("unwrap_or.tess");
    fs::write(
        &source,
        "fn maybe() -> Option<Int> {\n\
         \x20   return some(1);\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let a = maybe();\n\
         \x20   print(format(\"{}\\n\", a.unwrap_or(9)));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write unwrap_or fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "`unwrap_or` must fail closed");
    assert_eq!(result.status.code(), Some(1), "diagnostics exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C ninth slice: array methods (push/set/pop/sort/contains/slice)
// ---------------------------------------------------------------------------

fn arrays_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arrays_methods.tess")
}

#[test]
fn bootstrap_array_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-methods-mir");
    let source = arrays_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for array-methods fixture");
}

#[test]
fn bootstrap_array_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-methods-asm");
    let source = arrays_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for array-methods fixture");
}

#[test]
fn bootstrap_array_methods_win64_asm_matches_reference() {
    let dir = temp_dir("array-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_arrays_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&arrays_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for array-methods fixture"
    );
}

#[test]
fn bootstrap_array_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-methods-run");
    let source = arrays_methods_fixture();
    let expected = "4 9 2 5\n1 2 5 9\ntrue false\n2 2 5\npop=9\nnone\n3\n\
                    a b c\ntrue false\n2 a b\ntrue\nfalse true\n1 2\n";
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, expected);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_array_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-methods-deterministic");
    let source = arrays_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C eleventh slice: compound array index assignment (`xs[i] += v`)
// ---------------------------------------------------------------------------

fn compound_index_assign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_index_assign.tess")
}

#[test]
fn bootstrap_compound_index_assign_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound-index-assign-mir");
    let source = compound_index_assign_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for compound index assignment fixture"
    );
}

#[test]
fn bootstrap_compound_index_assign_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound-index-assign-asm");
    let source = compound_index_assign_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for compound index assignment fixture"
    );
}

#[test]
fn bootstrap_compound_index_assign_win64_asm_matches_reference() {
    let dir = temp_dir("compound-index-assign-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_compound_index_assign_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &compound_index_assign_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for compound index assignment fixture"
    );
}

#[test]
fn bootstrap_compound_index_assign_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound-index-assign-run");
    let source = compound_index_assign_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "1 25 3\n4 25 2\n4 5 0\n15\n1.75\n253\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_compound_index_assign_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound-index-assign-deterministic");
    let source = compound_index_assign_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// M23C tenth slice: whole-element array index assignment (`xs[i] = v`)
// ---------------------------------------------------------------------------

fn index_assign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("index_assign.tess")
}

#[test]
fn bootstrap_index_assign_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index-assign-mir");
    let source = index_assign_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for index assignment fixture");
}

#[test]
fn bootstrap_index_assign_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index-assign-asm");
    let source = index_assign_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for index assignment fixture");
}

#[test]
fn bootstrap_index_assign_win64_asm_matches_reference() {
    let dir = temp_dir("index-assign-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_index_assign_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&index_assign_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for index assignment fixture"
    );
}

#[test]
fn bootstrap_index_assign_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index-assign-run");
    let source = index_assign_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "1 20 3\n1 21 5\na z\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_index_assign_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index-assign-deterministic");
    let source = index_assign_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C thirteenth slice: String methods and scalar `to_string`
// (len/trim/to_upper/to_lower/to_string/contains/starts_with/ends_with/
// split/chars/parse_int)
// ---------------------------------------------------------------------------

fn string_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_methods.tess")
}

#[test]
fn bootstrap_string_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-methods-mir");
    let source = string_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for String methods fixture");
}

#[test]
fn bootstrap_string_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-methods-asm");
    let source = string_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for String methods fixture");
}

#[test]
fn bootstrap_string_methods_win64_asm_matches_reference() {
    let dir = temp_dir("string-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_string_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&string_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for String methods fixture"
    );
}

#[test]
fn bootstrap_string_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-methods-run");
    let source = string_methods_fixture();
    let expected = "11 HELLO, TESS hello, tess\ntrue true\ntrue\n3 a b c\n3 a c\n\
                    true 42 true\n200 -5 true x 1.5\nraw\n";
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, expected);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_string_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-methods-deterministic");
    let source = string_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_string_is_empty_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-is-empty-neg");
    let source = dir.join("string_is_empty.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let text = \"abc\";\n\
         \x20   print(format(\"{}\\n\", text.is_empty()));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write String is_empty fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!result.status.success(), "`String.is_empty` must fail closed");
    assert_eq!(result.status.code(), Some(1), "lowering errors exit 1");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("E4008"), "expected E4008, got: {stderr}");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C fourteenth slice: `std::cli`/`std::path`/`std::string` calls
// (args/env/exit, join/basename/dirname/extension, byte_slice/byte_find)
// ---------------------------------------------------------------------------

fn std_calls_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_calls.tess")
}

#[test]
fn bootstrap_std_calls_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-calls-mir");
    let source = std_calls_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for std calls fixture");
}

#[test]
fn bootstrap_std_calls_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-calls-asm");
    let source = std_calls_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(actual, expected, "bootstrap assembly differs for std calls fixture");
}

#[test]
fn bootstrap_std_calls_win64_asm_matches_reference() {
    let dir = temp_dir("std-calls-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_calls_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_calls_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std calls fixture"
    );
}

#[test]
fn bootstrap_std_calls_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-calls-run");
    let source = std_calls_fixture();
    let expected = "src/main.tess\nmain.tess\nsrc\next tess\nmissing none\n\
                    args true\nenv none\nbcd 2\n";
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, expected);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_std_calls_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-calls-deterministic");
    let source = std_calls_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C fifteenth slice: `std::fs` calls
// (read_text/write_text/write_bytes/copy/exists/is_dir/remove/list_dir)
// ---------------------------------------------------------------------------

fn std_fs_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_fs.tess")
}

#[test]
fn bootstrap_std_fs_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-fs-mir");
    let source = std_fs_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for std::fs fixture");
}

#[test]
fn bootstrap_std_fs_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-fs-asm");
    let source = std_fs_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::fs fixture"
    );
}

#[test]
fn bootstrap_std_fs_win64_asm_matches_reference() {
    let dir = temp_dir("std-fs-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_fs_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_fs_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::fs fixture"
    );
}

#[test]
fn bootstrap_std_fs_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-fs-run");
    let source = std_fs_fixture();
    let expected = "exists0 false\nexists1 true\nisdir false\nmkdir true\nread hello\n\
                    bytes 3\nlisted true\ngone false\n";

    let boot_dir = dir.join("boot");
    fs::create_dir_all(&boot_dir).expect("create bootstrap run dir");
    let boot_app = dir.join("boot-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&boot_app)
        .current_dir(&boot_dir)
        .output()
        .expect("run bootstrap app");
    assert!(
        output.status.success(),
        "bootstrap app failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);

    let reference_dir = dir.join("reference");
    fs::create_dir_all(&reference_dir).expect("create reference run dir");
    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .current_dir(&reference_dir)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
}

#[test]
fn bootstrap_std_fs_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-fs-deterministic");
    let source = std_fs_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C sixteenth slice: `std::process` calls
// (run/spawn/poll/read/write/wait/close_stdin/stdin_read/stdout_write)
// ---------------------------------------------------------------------------

fn std_process_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_process.tess")
}

#[test]
fn bootstrap_std_process_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-process-mir");
    let source = std_process_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for std::process fixture"
    );
}

#[test]
fn bootstrap_std_process_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-process-asm");
    let source = std_process_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::process fixture"
    );
}

#[test]
fn bootstrap_std_process_win64_asm_matches_reference() {
    let dir = temp_dir("std-process-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_process_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_process_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::process fixture"
    );
}

#[test]
fn bootstrap_std_process_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-process-run");
    let source = std_process_fixture();
    let expected = "code 0\nstdout hello-m23c\nbad true\nstderr true\nspawn true\n\
                    written 0\nwait 0\nstream spawned\nstdout-write\nflushed 0\n\
                    stdin 0\ndone\n";

    let boot_dir = dir.join("boot");
    fs::create_dir_all(&boot_dir).expect("create bootstrap run dir");
    let boot_app = dir.join("boot-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&boot_app)
        .current_dir(&boot_dir)
        .output()
        .expect("run bootstrap app");
    assert!(
        output.status.success(),
        "bootstrap app failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);

    let reference_dir = dir.join("reference");
    fs::create_dir_all(&reference_dir).expect("create reference run dir");
    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .current_dir(&reference_dir)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
}

#[test]
fn bootstrap_std_process_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-process-deterministic");
    let source = std_process_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C seventeenth slice: `std::dynlib` calls
// (open/close/abi_version/info/has_symbol/last_error) and `&`/`&var` refs
// ---------------------------------------------------------------------------

fn std_dynlib_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_dynlib.tess")
}

#[test]
fn bootstrap_std_dynlib_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-dynlib-mir");
    let source = std_dynlib_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for std::dynlib fixture"
    );
}

#[test]
fn bootstrap_std_dynlib_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-dynlib-asm");
    let source = std_dynlib_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::dynlib fixture"
    );
}

#[test]
fn bootstrap_std_dynlib_win64_asm_matches_reference() {
    let dir = temp_dir("std-dynlib-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_dynlib_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_dynlib_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::dynlib fixture"
    );
}

#[test]
fn bootstrap_std_dynlib_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-dynlib-run");
    let source = std_dynlib_fixture();
    let expected = "printf true\nmissing false\nversion err true\n\
                    info err true\nerror 0\nclosed err true\nopen err true\n";

    let boot_dir = dir.join("boot");
    fs::create_dir_all(&boot_dir).expect("create bootstrap run dir");
    let boot_app = dir.join("boot-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&boot_app)
        .current_dir(&boot_dir)
        .output()
        .expect("run bootstrap app");
    assert!(
        output.status.success(),
        "bootstrap app failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);

    let reference_dir = dir.join("reference");
    fs::create_dir_all(&reference_dir).expect("create reference run dir");
    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .current_dir(&reference_dir)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
}

#[test]
fn bootstrap_std_dynlib_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-dynlib-deterministic");
    let source = std_dynlib_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C eighteenth slice: `std::io` calls
// (stdin/stdout/stderr/read_line/write/flush)
// ---------------------------------------------------------------------------

fn std_io_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_io.tess")
}

fn run_with_stdin(exe: &Path, cwd: &Path, input: &str) -> std::process::Output {
    let mut child = Command::new(exe)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn std::io app");
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        stdin
            .write_all(input.as_bytes())
            .expect("write std::io stdin");
    }
    child.wait_with_output().expect("wait for std::io app")
}

#[test]
fn bootstrap_std_io_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-io-mir");
    let source = std_io_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for std::io fixture");
}

#[test]
fn bootstrap_std_io_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-io-asm");
    let source = std_io_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::io fixture"
    );
}

#[test]
fn bootstrap_std_io_win64_asm_matches_reference() {
    let dir = temp_dir("std-io-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_io_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_io_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::io fixture"
    );
}

#[test]
fn bootstrap_std_io_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-io-run");
    let source = std_io_fixture();
    let input = "hello-m23c\n";
    let expected_stdout = "handles 0 1 2\nio-out\nline hello-m23c\neof true\n";
    let expected_stderr = "io-err\n";

    let boot_dir = dir.join("boot");
    fs::create_dir_all(&boot_dir).expect("create bootstrap run dir");
    let boot_app = dir.join("boot-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let output = run_with_stdin(&boot_app, &boot_dir, input);
    assert!(
        output.status.success(),
        "bootstrap app failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected_stdout);
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected_stderr);

    let reference_dir = dir.join("reference");
    fs::create_dir_all(&reference_dir).expect("create reference run dir");
    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = run_with_stdin(&reference_app, &reference_dir, input);
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
    assert_eq!(String::from_utf8_lossy(&run.stderr), expected_stderr);
}

#[test]
fn bootstrap_std_io_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-io-deterministic");
    let source = std_io_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C twenty-eighth slice: `std::vec` module-qualified calls
// (len/push/set/pop/get/contains/slice/sort)
// ---------------------------------------------------------------------------

fn std_vec_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_vec.tess")
}

#[test]
fn bootstrap_std_vec_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-vec-mir");
    let source = std_vec_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for std::vec fixture");
}

#[test]
fn bootstrap_std_vec_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-vec-asm");
    let source = std_vec_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::vec fixture"
    );
}

#[test]
fn bootstrap_std_vec_win64_asm_matches_reference() {
    let dir = temp_dir("std-vec-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_vec_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_vec_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::vec fixture"
    );
}

#[test]
fn bootstrap_std_vec_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-vec-run");
    let source = std_vec_fixture();
    let expected = "len 3\nget 3\npop 4\nhas true\nslice 2 2\nempty false\nwords a b\n";
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, expected);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
}

#[test]
fn bootstrap_std_vec_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-vec-deterministic");
    let source = std_vec_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C twenty-ninth slice: `std::map` module-qualified calls
// (new/insert/get/remove/len/keys; Int/String keys, scalar/String values)
// ---------------------------------------------------------------------------

fn std_map_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map.tess")
}

const STD_MAP_OUTPUT: &str = "len 2\nget 2\nmissing true\nkeys a b\nafter 1\ngone true\n\
name ten\nflag true\nratio 0.5\nmark x\nbyte 200\nempty 0 true\n";

#[test]
fn bootstrap_std_map_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-mir");
    let source = std_map_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for std::map fixture");
}

#[test]
fn bootstrap_std_map_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-asm");
    let source = std_map_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for std::map fixture"
    );
}

#[test]
fn bootstrap_std_map_win64_asm_matches_reference() {
    let dir = temp_dir("std-map-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_map_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_map_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for std::map fixture"
    );
}

#[test]
fn bootstrap_std_map_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-run");
    let source = std_map_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STD_MAP_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app).output().expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), STD_MAP_OUTPUT);
}

#[test]
fn bootstrap_std_map_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-deterministic");
    let source = std_map_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_std_map_unsupported_key_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-bad-key");
    let source = dir.join("std_map_bad_key.tess");
    fs::write(
        &source,
        "import std::map;\n\nfn main() -> Unit {\n\
         \x20   let values: Map<Bool, Int> = map::new();\n\
         \x20   map::insert(values, true, 1);\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write unsupported key fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(
        !result.status.success(),
        "`Map<Bool, Int>` must fail closed"
    );
    assert_eq!(result.status.code(), Some(1), "compile errors exit 1");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

#[test]
fn bootstrap_std_map_unsupported_value_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-bad-value");
    let source = dir.join("std_map_bad_value.tess");
    fs::write(
        &source,
        "import std::map;\n\nfn main() -> Unit {\n\
         \x20   let values: Map<String, Int32> = map::new();\n\
         \x20   map::insert(values, \"a\", 1);\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write unsupported value fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(
        !result.status.success(),
        "`Map<String, Int32>` must fail closed"
    );
    assert_eq!(result.status.code(), Some(1), "compile errors exit 1");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

#[test]
fn bootstrap_std_map_call_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-neg");
    let source = dir.join("std_map_unsupported.tess");
    fs::write(
        &source,
        "import std::map;\n\nfn main() -> Unit {\n\
         \x20   let values: Map<String, Int> = map::new();\n\
         \x20   map::sort(values);\n\
         \x20   print(\"done\\n\");\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write std::map fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(
        !result.status.success(),
        "`std::map::sort` must fail closed"
    );
    assert_eq!(result.status.code(), Some(1), "compile errors exit 1");
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

fn std_map_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map_methods.tess")
}

#[test]
fn bootstrap_std_map_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-methods-mir");
    let source = std_map_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the Map method fixture"
    );
}

#[test]
fn bootstrap_std_map_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-methods-asm");
    let source = std_map_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the Map method fixture"
    );
}

#[test]
fn bootstrap_std_map_methods_win64_asm_matches_reference() {
    let dir = temp_dir("std-map-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_map_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_map_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the Map method fixture"
    );
}

#[test]
fn bootstrap_std_map_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-methods-run");
    let source = std_map_methods_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STD_MAP_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), STD_MAP_OUTPUT);
}

#[test]
fn bootstrap_std_map_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-methods-deterministic");
    let source = std_map_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_std_map_methods_unsupported_types_fail_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-methods-bad");
    for (label, source_text) in [
        (
            "key",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<Bool, Int> = Map::new();\n\
             \x20   values.insert(true, 1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "value",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<String, Int32> = Map::new();\n\
             \x20   values.insert(\"a\", 1);\n\
             \x20   return;\n\
             }\n",
        ),
    ] {
        let source = dir.join(format!("std_map_methods_bad_{label}.tess"));
        fs::write(&source, source_text).expect("write unsupported map method fixture");
        let output_path = dir.join(format!("neg-{label}"));
        let result = Command::new(compiler)
            .arg("build")
            .arg("--emit-mir")
            .arg("--no-link")
            .arg("-o")
            .arg(&output_path)
            .arg(&source)
            .env("PATH", "")
            .output()
            .expect("run bootstrap build");
        assert_eq!(
            result.status.code(),
            Some(1),
            "`Map` method unsupported {label} must exit 1"
        );
        assert!(
            !output_path.with_extension("mir").exists(),
            "failed compilation must not leave a partial MIR file"
        );
    }
}

fn std_map_strings_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map_strings.tess")
}

const STD_MAP_STRINGS_OUTPUT: &str = "get v1 k1\nkeys k1 k1\nreplace v22\nafter k1 v1\n\
gone true\nborrowed b2\nnum num 0\nempty 0 0\n";

#[test]
fn bootstrap_std_map_strings_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-strings-mir");
    let source = std_map_strings_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the Map string fixture"
    );
}

#[test]
fn bootstrap_std_map_strings_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-strings-asm");
    let source = std_map_strings_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the Map string fixture"
    );
}

#[test]
fn bootstrap_std_map_strings_win64_asm_matches_reference() {
    let dir = temp_dir("std-map-strings-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_map_strings_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&std_map_strings_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the Map string fixture"
    );
}

#[test]
fn bootstrap_std_map_strings_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-strings-run");
    let source = std_map_strings_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STD_MAP_STRINGS_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), STD_MAP_STRINGS_OUTPUT);
}

#[test]
fn bootstrap_std_map_strings_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-map-strings-deterministic");
    let source = std_map_strings_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// M23C thirty-second slice: std::json (parse/stringify, opaque Json)
// ---------------------------------------------------------------------------

fn std_json_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_json.tess")
}

const STD_JSON_OUTPUT: &str = "{\"name\":\"tess\",\"n\":1e2,\"ok\":true,\"items\":[1,2,\"x\"],\"nil\":null}\n\
{\"q\":\"a\\\"b\",\"nl\":\"x\\ny\",\"slash\":\"a/b\",\"u\":\"你好\"}\n\
{\"k\":1,\"k\":2}\n\
[-0,1.0,1e2,2E-3]\n\
true\n\
bad json: unexpected character at byte 7\n\
trail json: trailing characters at byte 5\n";

#[test]
fn bootstrap_std_json_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-json-mir");
    let source = std_json_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the json fixture"
    );
}

#[test]
fn bootstrap_std_json_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-json-asm");
    let source = std_json_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the json fixture"
    );
}

#[test]
fn bootstrap_std_json_win64_asm_matches_reference() {
    let dir = temp_dir("std-json-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_std_json_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&std_json_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the json fixture"
    );
}

#[test]
fn bootstrap_std_json_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-json-run");
    let source = std_json_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STD_JSON_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), STD_JSON_OUTPUT);
}

#[test]
fn bootstrap_std_json_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-json-deterministic");
    let source = std_json_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_std_json_rejects_non_json_arguments() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std-json-bad");
    for (label, source_text) in [
        (
            "parse",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::parse(1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "stringify",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::stringify(1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "unknown",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::lex(\"x\");\n\
             \x20   return;\n\
             }\n",
        ),
    ] {
        let source = dir.join(format!("std_json_bad_{label}.tess"));
        fs::write(&source, source_text).expect("write unsupported json fixture");
        let output_path = dir.join(format!("neg-{label}"));
        let result = Command::new(compiler)
            .arg("build")
            .arg("--emit-mir")
            .arg("--no-link")
            .arg("-o")
            .arg(&output_path)
            .arg(&source)
            .env("PATH", "")
            .output()
            .expect("run bootstrap build");
        assert_eq!(
            result.status.code(),
            Some(1),
            "`std::json` unsupported {label} must exit 1:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            !output_path.with_extension("mir").exists(),
            "failed compilation must not leave a partial MIR file"
        );
    }
}

// ---------------------------------------------------------------------------
// M23C thirty-third slice: generic `impl` methods
// ---------------------------------------------------------------------------

fn generic_impl_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_methods.tess")
}

const GENERIC_IMPL_METHODS_OUTPUT: &str = "11 hi true\n5 yo false\n4\n42 y\n\
8 r false\n3 w false\n9 m 7\n";

#[test]
fn bootstrap_generic_impl_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-methods-mir");
    let source = generic_impl_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic impl method fixture"
    );
}

#[test]
fn bootstrap_generic_impl_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-methods-asm");
    let source = generic_impl_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic impl method fixture"
    );
}

#[test]
fn bootstrap_generic_impl_methods_win64_asm_matches_reference() {
    let dir = temp_dir("generic-impl-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_generic_impl_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&generic_impl_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic impl method fixture"
    );
}

#[test]
fn bootstrap_generic_impl_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-methods-run");
    let source = generic_impl_methods_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_IMPL_METHODS_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_IMPL_METHODS_OUTPUT
    );
}

#[test]
fn bootstrap_generic_impl_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-methods-deterministic");
    let source = generic_impl_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// M23C 35th slice: trait default methods
// ---------------------------------------------------------------------------

fn trait_default_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_methods.tess")
}

const TRAIT_DEFAULT_METHODS_OUTPUT: &str =
    "hello tess hello tess+hello tess unit 7 unit 7+unit 7 2 9 hello tess unit 7 \n";

#[test]
fn bootstrap_trait_default_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-methods-mir");
    let source = trait_default_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the trait default methods fixture"
    );
}

#[test]
fn bootstrap_trait_default_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-methods-asm");
    let source = trait_default_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the trait default methods fixture"
    );
}

#[test]
fn bootstrap_trait_default_methods_win64_asm_matches_reference() {
    let dir = temp_dir("trait-default-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_trait_default_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&trait_default_methods_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the trait default methods fixture"
    );
}

#[test]
fn bootstrap_trait_default_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-methods-run");
    let source = trait_default_methods_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, TRAIT_DEFAULT_METHODS_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        TRAIT_DEFAULT_METHODS_OUTPUT
    );
}

// ---------------------------------------------------------------------------
// M23C 36th slice: generic trait impls
// ---------------------------------------------------------------------------

fn generic_trait_impl_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_trait_impl.tess")
}

const GENERIC_TRAIT_IMPL_OUTPUT: &str =
    "override box override box! 7 hi 5 9 override box override box \n";

#[test]
fn bootstrap_generic_trait_impl_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-trait-impl-mir");
    let source = generic_trait_impl_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic trait impl fixture"
    );
}

#[test]
fn bootstrap_generic_trait_impl_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-trait-impl-asm");
    let source = generic_trait_impl_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic trait impl fixture"
    );
}

#[test]
fn bootstrap_generic_trait_impl_win64_asm_matches_reference() {
    let dir = temp_dir("generic-trait-impl-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_generic_trait_impl_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&generic_trait_impl_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic trait impl fixture"
    );
}

#[test]
fn bootstrap_generic_trait_impl_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-trait-impl-run");
    let source = generic_trait_impl_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_TRAIT_IMPL_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_TRAIT_IMPL_OUTPUT
    );
}

#[test]
fn bootstrap_generic_trait_impl_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-trait-impl-deterministic");
    let source = generic_trait_impl_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_trait_impl_uninferable_call_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-trait-impl-bad");
    let source = dir.join("generic_trait_impl_bad.tess");
    fs::write(
        &source,
        "trait Empty<A> {\n\
         \x20   fn make(self: &Self, x: Int) -> A;\n\
         }\n\n\
         struct W<T> {\n\
         \x20   pub v: T,\n\
         }\n\n\
         impl<T, A> Empty<A> for W<T> {\n\
         \x20   fn make(self: &Self, x: Int) -> A {\n\
         \x20       panic(\"none\");\n\
         \x20   }\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let w = W { v: 1 };\n\
         \x20   let value = w.make(1);\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write uninferable generic trait impl fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert_eq!(
        result.status.code(),
        Some(1),
        "uninferable generic trait impl must exit 1:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C 34th slice: generic structs and impl-level generics
// ---------------------------------------------------------------------------

fn generic_struct_impl_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_impl.tess")
}

const GENERIC_STRUCT_IMPL_OUTPUT: &str = "41 5 7 3 hi k 9 k 105 3 4 g\n";

#[test]
fn bootstrap_generic_struct_impl_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-struct-impl-mir");
    let source = generic_struct_impl_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic struct/impl fixture"
    );
}

#[test]
fn bootstrap_generic_struct_impl_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-struct-impl-asm");
    let source = generic_struct_impl_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic struct/impl fixture"
    );
}

#[test]
fn bootstrap_generic_struct_impl_win64_asm_matches_reference() {
    let dir = temp_dir("generic-struct-impl-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_generic_struct_impl_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&generic_struct_impl_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic struct/impl fixture"
    );
}

#[test]
fn bootstrap_generic_struct_impl_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-struct-impl-run");
    let source = generic_struct_impl_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_STRUCT_IMPL_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_STRUCT_IMPL_OUTPUT
    );
}

#[test]
fn bootstrap_generic_impl_methods_uninferable_call_fails_closed() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-methods-bad");
    let source = dir.join("generic_impl_methods_bad.tess");
    fs::write(
        &source,
        "struct Holder {\n\
         \x20   var value: Int,\n\
         }\n\n\
         impl Holder {\n\
         \x20   pub fn magic<T>(self: &Self) -> T {\n\
         \x20       panic(\"no value\");\n\
         \x20   }\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let holder = Holder { value: 1 };\n\
         \x20   let value = holder.magic();\n\
         \x20   print(format(\"{}\\n\", value));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write uninferable generic method fixture");
    let output_path = dir.join("neg");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output_path)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert_eq!(
        result.status.code(),
        Some(1),
        "uninferable generic method must exit 1:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !output_path.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C nineteenth slice: generic enums
// (explicit annotations, argument inference and payload bindings)
// ---------------------------------------------------------------------------

fn generic_enum_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum.tess")
}

#[test]
fn bootstrap_generic_enum_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-enum-mir");
    let source = generic_enum_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for generic enum fixture"
    );
}

#[test]
fn bootstrap_generic_enum_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-enum-asm");
    let source = generic_enum_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for generic enum fixture"
    );
}

#[test]
fn bootstrap_generic_enum_win64_asm_matches_reference() {
    let dir = temp_dir("generic-enum-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_generic_enum_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&generic_enum_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for generic enum fixture"
    );
}

#[test]
fn bootstrap_generic_enum_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-enum-run");
    let source = generic_enum_fixture();
    let expected_stdout = "1 x\nhas 5\nempty2\nhas 9\n";

    let boot_app = dir.join("boot-app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&boot_app)
        .current_dir(&dir)
        .output()
        .expect("run bootstrap app");
    assert!(
        output.status.success(),
        "bootstrap app failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected_stdout);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .current_dir(&dir)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

#[test]
fn bootstrap_generic_enum_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-enum-deterministic");
    let source = generic_enum_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C twentieth slice: bootstrap `impl` methods and static methods
// ---------------------------------------------------------------------------

fn impl_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_methods.tess")
}

fn impl_cross_module_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_main.tess")
}

#[test]
fn bootstrap_impl_methods_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-methods-mir");
    let source = impl_methods_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for impl methods fixture"
    );
}

#[test]
fn bootstrap_impl_methods_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-methods-asm");
    let source = impl_methods_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for impl methods fixture"
    );
}

#[test]
fn bootstrap_impl_methods_win64_asm_matches_reference() {
    let dir = temp_dir("impl-methods-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_impl_methods_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &impl_methods_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for impl methods fixture"
    );
}

#[test]
fn bootstrap_impl_methods_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-methods-run");
    let source = impl_methods_fixture();
    let expected_stdout = "5 10 c\n";

    let boot_stdout = build_and_run_bootstrap(compiler, &source, &dir.join("boot-app"));
    assert_eq!(boot_stdout, expected_stdout);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

#[test]
fn bootstrap_impl_methods_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-methods-deterministic");
    let source = impl_methods_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_impl_cross_module_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-cross-mir");
    let source = impl_cross_module_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for cross-module impl fixture"
    );
}

#[test]
fn bootstrap_impl_cross_module_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-cross-asm");
    let source = impl_cross_module_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = emit_asm_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for cross-module impl fixture"
    );
}

#[test]
fn bootstrap_impl_cross_module_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl-cross-run");
    let source = impl_cross_module_fixture();
    let expected_stdout = "9 3\n";

    let boot_stdout = build_and_run_bootstrap(compiler, &source, &dir.join("boot-app"));
    assert_eq!(boot_stdout, expected_stdout);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

// ---------------------------------------------------------------------------
// M23C twenty-first slice: reference method receivers, call argument hints
// and built-in call result types
// ---------------------------------------------------------------------------

fn ref_receivers_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("ref_receivers.tess")
}

fn arg_hints_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arg_hints.tess")
}

#[test]
fn bootstrap_ref_receivers_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("ref-receivers-mir");
    let source = ref_receivers_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for reference receivers fixture"
    );
}

#[test]
fn bootstrap_ref_receivers_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("ref-receivers-asm");
    let source = ref_receivers_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for reference receivers fixture"
    );
}

#[test]
fn bootstrap_ref_receivers_win64_asm_matches_reference() {
    let dir = temp_dir("ref-receivers-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_ref_receivers_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&ref_receivers_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for reference receivers fixture"
    );
}

#[test]
fn bootstrap_ref_receivers_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("ref-receivers-run");
    let source = ref_receivers_fixture();
    let expected_stdout = "2\n1\n2\n3\n";

    let boot_stdout = build_and_run_bootstrap(compiler, &source, &dir.join("boot-app"));
    assert_eq!(boot_stdout, expected_stdout);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

#[test]
fn bootstrap_ref_receivers_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("ref-receivers-deterministic");
    let source = ref_receivers_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_arg_hints_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-hints-mir");
    let source = arg_hints_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(
        Path::new(env!("CARGO_BIN_EXE_tessrc")),
        &source,
        &dir,
        "ref",
    );
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for argument hints fixture"
    );
}

#[test]
fn bootstrap_arg_hints_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-hints-asm");
    let source = arg_hints_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for argument hints fixture"
    );
}

#[test]
fn bootstrap_arg_hints_win64_asm_matches_reference() {
    let dir = temp_dir("arg-hints-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_arg_hints_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&arg_hints_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for argument hints fixture"
    );
}

#[test]
fn bootstrap_arg_hints_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-hints-run");
    let source = arg_hints_fixture();
    let expected_stdout = "0 0 2\n!0\nx 0\n";

    let boot_stdout = build_and_run_bootstrap(compiler, &source, &dir.join("boot-app"));
    assert_eq!(boot_stdout, expected_stdout);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

#[test]
fn bootstrap_arg_hints_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-hints-deterministic");
    let source = arg_hints_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// M23C twenty-second slice: UTF-8 string emission and `std::string::byte_at`
// ---------------------------------------------------------------------------

fn utf8_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("utf8_strings.tess")
}

#[test]
fn bootstrap_utf8_strings_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("utf8-mir");
    let source = utf8_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for the UTF-8 fixture");
}

#[test]
fn bootstrap_utf8_strings_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("utf8-asm");
    let source = utf8_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the UTF-8 fixture"
    );
}

#[test]
fn bootstrap_utf8_strings_win64_asm_matches_reference() {
    let dir = temp_dir("utf8-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_utf8_strings_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&utf8_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the UTF-8 fixture"
    );
}

#[test]
fn bootstrap_utf8_strings_obj_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("utf8-obj");
    let source = utf8_fixture();
    let actual = emit_obj_with(compiler, &source, &dir, "boot");
    let expected = emit_obj_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap object differs for the UTF-8 fixture");
}

#[test]
fn bootstrap_utf8_strings_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("utf8-run");
    let app = dir.join("app");
    let output = build_and_run_bootstrap(compiler, &utf8_fixture(), &app);
    assert_eq!(output, "héllo—§\n11\n195\n-1\né\n");
}

#[test]
fn bootstrap_utf8_strings_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("utf8-determinism");
    let source = utf8_fixture();
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
    let first_obj = emit_obj_with(compiler, &source, &dir, "first-obj");
    let second_obj = emit_obj_with(compiler, &source, &dir, "second-obj");
    assert_eq!(first_obj, second_obj, "bootstrap object is not deterministic");
}

// ---------------------------------------------------------------------------
// M23C twenty-third slice: array `get` and Int64 boundary literals
// ---------------------------------------------------------------------------

fn array_get_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get.tess")
}

fn int_min_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("int_min.tess")
}

#[test]
fn bootstrap_array_get_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-mir");
    let source = array_get_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for the array get fixture");
}

#[test]
fn bootstrap_array_get_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-asm");
    let source = array_get_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get fixture"
    );
}

#[test]
fn bootstrap_array_get_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_array_get_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&array_get_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get fixture"
    );
}

#[test]
fn bootstrap_array_get_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-run");
    let app = dir.join("app");
    let output = build_and_run_bootstrap(compiler, &array_get_fixture(), &app);
    assert_eq!(output, "hit 20\noob\nneg\nempty\nunwrap 30\nname ann\n");
}

#[test]
fn bootstrap_array_get_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-determinism");
    let source = array_get_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first-mir");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second-mir");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

#[test]
fn bootstrap_int_min_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("int-min-mir");
    let source = int_min_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for the Int64 boundary fixture");
}

#[test]
fn bootstrap_int_min_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("int-min-asm");
    let source = int_min_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the Int64 boundary fixture"
    );
}

#[test]
fn bootstrap_int_min_win64_asm_matches_reference() {
    let dir = temp_dir("int-min-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_int_min_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&int_min_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the Int64 boundary fixture"
    );
}

#[test]
fn bootstrap_int_min_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("int-min-run");
    let app = dir.join("app");
    let output = build_and_run_bootstrap(compiler, &int_min_fixture(), &app);
    assert_eq!(
        output,
        "min -9223372036854775808 max 9223372036854775807 hex -9223372036854775808\nneg -42\n"
    );
}

#[test]
fn bootstrap_int_min_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("int-min-determinism");
    let source = int_min_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first-mir");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second-mir");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(first_asm, second_asm, "bootstrap assembly is not deterministic");
}

/// The run-corpus fixtures closed by these slices must build and behave the
/// same through the bootstrap and the reference compiler.
#[test]
fn bootstrap_corpus_gap_fixtures_run() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("corpus-gaps-run");
    let cases: [(&str, &str); 3] = [
        (
            "m3/arrays_for.tess",
            "total=10\nv=20\nmissing\ni=0\ni=1\ni=2\nlen=2 first=5\nnine\n",
        ),
        (
            "ok/cast.tess",
            "y=200\nz=200\nk=-5\ns=255\nmin=-9223372036854775808\n",
        ),
        (
            "m7/float_char.tess",
            "sum=8 ratio=2.25 neg=-3.5 ch=A next=B code=65\n1.5 A\nmatch=A\n",
        ),
    ];
    for (index, (relative, expected)) in cases.iter().enumerate() {
        let source = repo_root()
            .join("compiler")
            .join("tests")
            .join("fixtures")
            .join("run")
            .join(relative);
        let app = dir.join(format!("boot-{index}"));
        let output = build_and_run_bootstrap(compiler, &source, &app);
        assert_eq!(output, *expected, "bootstrap output differs for `{relative}`");

        let reference_app = dir.join(format!("ref-{index}"));
        let build = tessrc()
            .arg("build")
            .arg("-o")
            .arg(&reference_app)
            .arg(&source)
            .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
            .output()
            .expect("reference build");
        assert!(
            build.status.success(),
            "reference build failed for `{relative}`:\n{}{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&reference_app)
            .output()
            .expect("run reference app");
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            *expected,
            "reference output differs for `{relative}`"
        );
    }
}

/// The bootstrap must lower its own module graph without MIR diagnostics.
/// This is the stage2 prerequisite the twenty-first slice converges on; it is
/// memory-heavy for the 8 GiB development machine, so the test suite should be
/// run with `--test-threads=1`.
#[test]
fn bootstrap_self_sources_lower_to_mir() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self-sources-mir");
    let entry = repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess");
    let output = dir.join("self");
    let result = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&entry)
        .env("PATH", "")
        .output()
        .expect("run bootstrap self-source lowering");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success(),
        "bootstrap self-source lowering failed:\n{stderr}"
    );
    assert!(
        !stderr.contains("E4008") && !stderr.contains("E3001"),
        "unexpected lowering diagnostics:\n{stderr}"
    );
    let mir = fs::metadata(output.with_extension("mir")).expect("self-source MIR emitted");
    assert!(mir.len() > 0, "self-source MIR is empty");
}

// ---------------------------------------------------------------------------
// M23C twenty-sixth slice: non-capturing lambdas (function pointers)
// ---------------------------------------------------------------------------

fn lambdas_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("lambdas.tess")
}

fn lambda_corpus_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run")
        .join("m7")
        .join("lambda_unsafe.tess")
}

#[test]
fn bootstrap_lambda_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("lambda-mir");
    let source = lambdas_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap MIR differs for lambda fixture");
}

#[test]
fn bootstrap_lambda_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("lambda-asm");
    let source = lambdas_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for lambda fixture"
    );
}

#[test]
fn bootstrap_lambda_win64_asm_matches_reference() {
    let dir = temp_dir("lambda-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_lambdas_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&lambdas_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for lambda fixture"
    );
}

#[test]
fn bootstrap_lambda_obj_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("lambda-obj");
    let source = lambdas_fixture();
    let actual = emit_obj_with(compiler, &source, &dir, "boot");
    let expected = emit_obj_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(actual, expected, "bootstrap object differs for lambda fixture");
}

#[test]
fn bootstrap_lambda_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("lambda-run");
    let source = lambda_corpus_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, "42\n10\n42\n11\nunsafe\n");

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), output);
}

#[test]
fn bootstrap_lambda_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("lambda-det");
    let source = lambdas_fixture();
    let first = emit_mir_with(compiler, &source, &dir, "a");
    let second = emit_mir_with(compiler, &source, &dir, "b");
    assert_eq!(first, second, "bootstrap lambda MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "c");
    let second_asm = emit_asm_with(compiler, &source, &dir, "d");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap lambda assembly is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// M23C twenty-seventh slice: generic function monomorphisation and static
// trait dispatch
// ---------------------------------------------------------------------------

fn generic_mono_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_mono.tess")
}

fn generic_trait_corpus_fixture(module: &str) -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run")
        .join(module)
        .join("generic_trait.tess")
}

#[test]
fn bootstrap_generic_mono_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-mono-mir");
    let source = generic_mono_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for generic monomorphisation fixture"
    );
}

#[test]
fn bootstrap_generic_mono_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-mono-asm");
    let source = generic_mono_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for generic monomorphisation fixture"
    );
}

#[test]
fn bootstrap_generic_mono_win64_asm_matches_reference() {
    let dir = temp_dir("generic-mono-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_generic_mono_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&generic_mono_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for generic monomorphisation fixture"
    );
}

#[test]
fn bootstrap_generic_mono_obj_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-mono-obj");
    let source = generic_mono_fixture();
    let actual = emit_obj_with(compiler, &source, &dir, "boot");
    let expected = emit_obj_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap object differs for generic monomorphisation fixture"
    );
}

#[test]
fn bootstrap_generic_trait_corpus_runs() {
    let compiler = bootstrap_compiler();
    for module in ["m3", "m7"] {
        let dir = temp_dir(&format!("generic-trait-run-{module}"));
        let source = generic_trait_corpus_fixture(module);
        let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
        assert_eq!(output, "daily: 12 lines\n", "{module}/generic_trait output");

        let reference_app = dir.join("reference-app");
        let build = tessrc()
            .arg("build")
            .arg("-o")
            .arg(&reference_app)
            .arg(&source)
            .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
            .output()
            .expect("reference build");
        assert!(
            build.status.success(),
            "reference build failed:\n{}{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&reference_app)
            .output()
            .expect("run reference app");
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout), output);
    }
}

#[test]
fn bootstrap_generic_mono_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-mono-det");
    let source = generic_mono_fixture();
    let first = emit_mir_with(compiler, &source, &dir, "a");
    let second = emit_mir_with(compiler, &source, &dir, "b");
    assert_eq!(
        first, second,
        "bootstrap generic monomorphisation MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "c");
    let second_asm = emit_asm_with(compiler, &source, &dir, "d");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap generic monomorphisation assembly is not deterministic"
    );
}

#[test]
fn capturing_lambda_fails_closed() {
    let dir = temp_dir("lambda-capture");
    let source = dir.join("capture.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n\
         \x20   let base = 5;\n\
         \x20   let add = fn(x: Int) -> Int {\n\
         \x20       return x + base;\n\
         \x20   };\n\
         \x20   print(format(\"{}\\n\", add(1).to_string()));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write capture fixture");

    let reference = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(dir.join("ref"))
        .arg(&source)
        .output()
        .expect("run reference build");
    assert!(!reference.status.success(), "reference must reject captures");
    let reference_text = format!(
        "{}{}",
        String::from_utf8_lossy(&reference.stdout),
        String::from_utf8_lossy(&reference.stderr)
    );
    assert!(
        reference_text.contains("E4008"),
        "reference capture rejection: {reference_text}"
    );

    let compiler = bootstrap_compiler();
    let output = dir.join("boot");
    let bootstrap = Command::new(compiler)
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap build");
    assert!(!bootstrap.status.success(), "bootstrap must reject captures");
    assert_eq!(bootstrap.status.code(), Some(1), "lowering errors exit 1");
    assert!(
        String::from_utf8_lossy(&bootstrap.stderr).contains("E4008"),
        "bootstrap capture rejection: {}",
        String::from_utf8_lossy(&bootstrap.stderr)
    );
    assert!(
        !output.with_extension("mir").exists(),
        "failed lowering must not leave a partial MIR file"
    );
}

fn map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_reclaim.tess")
}

fn map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_reclaim_memory.tess")
}

const MAP_RECLAIM_OUTPUT: &str = "made 2 10\nalias 3 30\ninner 4\nouter 4\nfirst 1\n\
second 1 2\npass 4 4\nearly-yes 90\nearly-no 80\nloop 1 0\nloop 1 4\n\
field 10\narray 10\noption 10\ndone\n";

#[test]
fn bootstrap_map_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-reclaim-mir");
    let source = map_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map reclamation fixture"
    );
}

#[test]
fn bootstrap_map_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-reclaim-asm");
    let source = map_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map reclamation fixture"
    );
}

#[test]
fn bootstrap_map_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("map-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_map_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&map_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map reclamation fixture"
    );
}

#[test]
fn bootstrap_map_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-reclaim-run");
    let source = map_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), MAP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_map_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-reclaim-deterministic");
    let source = map_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_reclaim_releases_objects_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-reclaim-memory");
    let source = map_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // One million maps with four entries each would need well over 128 MiB if
    // the map objects were never released; the reclaiming build stays under a
    // small fraction of this cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 64).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "reclaimed\n");
}

// ---------------------------------------------------------------------------
// M23C thirty-eighth slice: maps carried by structs/arrays/enums/Option/Result
// ---------------------------------------------------------------------------

fn agg_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_map_reclaim.tess")
}

fn agg_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_map_reclaim_memory.tess")
}

const AGG_MAP_RECLAIM_OUTPUT: &str = "field 2 10\nrewrite 30 30 10\narray 1 40 3\n\
option 20\nenum 3\nok 10\nerr 20\ntry 10\nreturn 2\nloop 0\nloop 4\ndone\n";

#[test]
fn bootstrap_agg_map_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-map-reclaim-mir");
    let source = agg_map_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_map_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-map-reclaim-asm");
    let source = agg_map_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_map_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("agg-map-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_agg_map_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&agg_map_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_map_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-map-reclaim-run");
    let source = agg_map_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, AGG_MAP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), AGG_MAP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_agg_map_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-map-reclaim-deterministic");
    let source = agg_map_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_agg_map_reclaim_releases_carried_maps_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-map-reclaim-memory");
    let source = agg_map_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 400k iterations with four maps each stay well under this cap only when
    // the maps carried by the aggregates are released; leaked maps would need
    // well over 200 MiB (the aggregate objects themselves still leak ~56 MiB).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "reclaimed\n");
}

// ---------------------------------------------------------------------------
// M23C thirty-ninth slice: maps carried two-plus levels deep (struct-in-struct,
// struct with `[Map]`, nested Option/Result) and `slice` array ownership
// ---------------------------------------------------------------------------

fn nested_agg_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_agg_map_reclaim.tess")
}

fn nested_agg_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_agg_map_reclaim_memory.tess")
}

const NESTED_AGG_MAP_RECLAIM_OUTPUT: &str = "outer 10 2\nalias 20 20\nbags 1 30\n\
bags2 40\nnested 50 60\nresult 70 2\nslice 2 120\nloop 200 2\nloop 210 2\n\
loop 220 2\nmutate 400 410\ndone\n";

#[test]
fn bootstrap_nested_agg_map_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-agg-map-reclaim-mir");
    let source = nested_agg_map_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_agg_map_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-agg-map-reclaim-asm");
    let source = nested_agg_map_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_agg_map_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("nested-agg-map-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_nested_agg_map_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&nested_agg_map_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested aggregate map reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_agg_map_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-agg-map-reclaim-run");
    let source = nested_agg_map_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_AGG_MAP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_AGG_MAP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_nested_agg_map_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-agg-map-reclaim-deterministic");
    let source = nested_agg_map_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_agg_map_reclaim_releases_carried_maps_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-agg-map-reclaim-memory");
    let source = nested_agg_map_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 200k iterations each construct a struct-in-struct, a struct with
    // `[Map]`, and a nested `Option<Option<Map>>`. Leaked carried maps would
    // exceed ~300 MiB; reclaiming them keeps the run well under the cap (the
    // struct/enum objects and array shells still leak by design).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "reclaimed\n");
}

// ---------------------------------------------------------------------------
// M23C fortieth slice: maps reachable through aggregate array elements
// (struct/enum elements) released when the buffer's last owner leaves scope
// ---------------------------------------------------------------------------

fn agg_array_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_array_map_reclaim.tess")
}

fn agg_array_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_array_map_reclaim_memory.tess")
}

const AGG_ARRAY_MAP_RECLAIM_OUTPUT: &str = "literal 2 30 40\ncopy 50 50\n\
borrow 60 60 60\nloop 0 100\nloop 1 110\nloop 2 120\nreturn 2 20\n\
nested 1 70 1\noption 2 80\noption2 none\nenum 2\nenum-has 90\nenum2 empty\n\
repeat 2 110\nmutate 2 140 130\ndone\n";

#[test]
fn bootstrap_agg_array_map_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-array-map-reclaim-mir");
    let source = agg_array_map_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the aggregate array map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_array_map_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-array-map-reclaim-asm");
    let source = agg_array_map_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the aggregate array map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_array_map_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("agg-array-map-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_agg_array_map_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&agg_array_map_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the aggregate array map reclamation fixture"
    );
}

#[test]
fn bootstrap_agg_array_map_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-array-map-reclaim-run");
    let source = agg_array_map_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, AGG_ARRAY_MAP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        AGG_ARRAY_MAP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_agg_array_map_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-array-map-reclaim-deterministic");
    let source = agg_array_map_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_agg_array_map_reclaim_releases_elements_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("agg-array-map-reclaim-memory");
    let source = agg_array_map_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 150k iterations each build arrays of map-carrying struct/enum elements.
    // Leaked element maps would exceed ~250 MiB; walking the elements keeps the
    // run well under the cap (the struct/enum objects and array shells still
    // leak by design).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "reclaimed\n");
}

// ---------------------------------------------------------------------------
// M23C forty-first slice: struct and user-enum object bodies freed at scope
// exit, reassignment, break/continue and discarded transfers
// ---------------------------------------------------------------------------

fn struct_enum_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_object_reclaim.tess")
}

fn struct_enum_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_object_reclaim_memory.tess")
}

const STRUCT_ENUM_OBJECT_RECLAIM_OUTPUT: &str = "point 1 2 3\nwrap 4 5 6 7\n\
cell 8\nempty\nloop 0 0 10\nloop 1 1 11\nloop 2 2 12\nbefore 20\nafter 23\n\
enum before 30\nenum after empty\nalias 40 40 42\nconsume 153\n\
consume src 51\nmade 60 61 62\nmade cell 70\narray cell 80\n\
field cell 81 2\noption 90\nresult 91\ndone\n";

#[test]
fn bootstrap_struct_enum_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-object-reclaim-mir");
    let source = struct_enum_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the struct/enum object reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-object-reclaim-asm");
    let source = struct_enum_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the struct/enum object reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("struct-enum-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_struct_enum_object_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&struct_enum_object_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the struct/enum object reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-object-reclaim-run");
    let source = struct_enum_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STRUCT_ENUM_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        STRUCT_ENUM_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_struct_enum_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-object-reclaim-deterministic");
    let source = struct_enum_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_struct_enum_object_reclaim_releases_objects_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-object-reclaim-memory");
    let source = struct_enum_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 2M iterations each allocate one 4-field struct (48 bytes with the
    // allocator header) and one user-enum object (32 bytes). Leaked blocks
    // would exceed ~150 MiB; freeing them per iteration keeps the run well
    // under the 128 MiB cap (Option/Result bodies still leak by design).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000003000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C forty-second slice: built-in Option/Result object bodies freed at
// scope exit, straight-line reassignment, break/continue
// ---------------------------------------------------------------------------

fn option_result_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_object_reclaim.tess")
}

fn option_result_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_object_reclaim_memory.tess")
}

const OPTION_RESULT_OBJECT_RECLAIM_OUTPUT: &str = "some 1\nok 2\nnone\nerr 3\n\
alias 10 11\ntake 12\ntake src 11\narray some 20\narray none\nfield 21 2\n\
before 30\nafter 31\nbranch 40\nbranch keep 42\nparam 2 50\nloop 36\nchain 51\nunwrap 60\n\
is_some true true\nnested 70\nmade 80\njump 90\njump 92\ndone\n";

#[test]
fn bootstrap_option_result_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-object-reclaim-mir");
    let source = option_result_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the Option/Result object reclamation fixture"
    );
}

#[test]
fn bootstrap_option_result_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-object-reclaim-asm");
    let source = option_result_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the Option/Result object reclamation fixture"
    );
}

#[test]
fn bootstrap_option_result_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("option-result-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_option_result_object_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &option_result_object_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the Option/Result object reclamation fixture"
    );
}

#[test]
fn bootstrap_option_result_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-object-reclaim-run");
    let source = option_result_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, OPTION_RESULT_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        OPTION_RESULT_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_option_result_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-object-reclaim-deterministic");
    let source = option_result_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_option_result_object_reclaim_releases_objects_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option-result-object-reclaim-memory");
    let source = option_result_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M iterations each allocate one Option and two Result objects (16 bytes
    // plus the allocator header). Leaked blocks would exceed ~250 MiB;
    // freeing them per iteration keeps the run well under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 9000000000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C forty-third slice: 16-byte array shells freed at scope exit,
// straight-line reassignment, break/continue and return transfer
// ---------------------------------------------------------------------------

fn array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_shell_reclaim.tess")
}

fn array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_shell_reclaim_memory.tess")
}

const ARRAY_SHELL_RECLAIM_OUTPUT: &str = "literal 3 2\nrepeat 4\nalias 10 30\n\
reassign 3\ntake 2\ntake src 6\nfield 9 1\nstrings 2\nstring src s7\njump 2\nmade 3\nborrow 3\nloop 12\ndone\n";

#[test]
fn bootstrap_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-shell-reclaim-mir");
    let source = array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-shell-reclaim-asm");
    let source = array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_array_shell_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&array_shell_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-shell-reclaim-run");
    let source = array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-shell-reclaim-deterministic");
    let source = array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_shell_reclaim_releases_shells_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-shell-reclaim-memory");
    let source = array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M iterations each allocate one 16-byte shell and its 32-byte buffer
    // header. Without shell reclamation the leaked blocks exceed 128 MiB;
    // freeing them per iteration keeps the run well under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C forty-fourth slice: by-value array parameter shells released at every
// function exit
// ---------------------------------------------------------------------------

fn param_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("param_shell_reclaim.tess")
}

fn param_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("param_shell_reclaim_memory.tess")
}

const PARAM_SHELL_RECLAIM_OUTPUT: &str = "total 6\ntake4 11\nidentity 3 1\n\
checked ok 5\nearly err 11\nborrow 3\nonward 12\nnames 2 a1\ndone\n";

#[test]
fn bootstrap_param_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("param-shell-reclaim-mir");
    let source = param_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the parameter shell reclamation fixture"
    );
}

#[test]
fn bootstrap_param_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("param-shell-reclaim-asm");
    let source = param_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the parameter shell reclamation fixture"
    );
}

#[test]
fn bootstrap_param_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("param-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_param_shell_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&param_shell_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the parameter shell reclamation fixture"
    );
}

#[test]
fn bootstrap_param_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("param-shell-reclaim-run");
    let source = param_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PARAM_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PARAM_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_param_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("param-shell-reclaim-deterministic");
    let source = param_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_param_shell_reclaim_releases_shells_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("param-shell-reclaim-memory");
    let source = param_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M calls each clone eight 16-byte parameter shells. Without parameter
    // shell reclamation the leaked blocks (about 384 MiB) exceed 128 MiB;
    // freeing each shell at function exit keeps the run well under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 48000000\n"
    );
}

fn iter_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("iter_shell_reclaim.tess")
}

fn iter_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("iter_shell_reclaim_memory.tess")
}

const ITER_SHELL_RECLAIM_OUTPUT: &str = "literal 6\nguard 4\nearly 20 0\n\
repeat 15\nwalk 18\nname a\nname b\npairs 21\ndone\n";

#[test]
fn bootstrap_iter_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("iter-shell-reclaim-mir");
    let source = iter_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the iteration shell reclamation fixture"
    );
}

#[test]
fn bootstrap_iter_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("iter-shell-reclaim-asm");
    let source = iter_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the iteration shell reclamation fixture"
    );
}

#[test]
fn bootstrap_iter_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("iter-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_iter_shell_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&iter_shell_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the iteration shell reclamation fixture"
    );
}

#[test]
fn bootstrap_iter_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("iter-shell-reclaim-run");
    let source = iter_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ITER_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ITER_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_iter_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("iter-shell-reclaim-deterministic");
    let source = iter_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_iter_shell_reclaim_releases_shells_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("iter-shell-reclaim-memory");
    let source = iter_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M passes each create a four-element array literal shell and buffer.
    // Without iteration shell reclamation the leaked blocks (about 240 MiB)
    // exceed 128 MiB; releasing them at loop exit keeps the run under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 18000012000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C forty-sixth slice: call argument array shell reclamation
// ---------------------------------------------------------------------------

fn arg_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arg_shell_reclaim.tess")
}

fn arg_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arg_shell_reclaim_memory.tess")
}

const ARG_SHELL_RECLAIM_OUTPUT: &str = "direct 3\nparen 2\ngeneric 9\n\
method_generic 2\nimpl_generic 22\nmethod 13\nstatic 2\nnested 2\n\
returned 2 2\nnames 2\ntags 2\ndone\n";

#[test]
fn bootstrap_arg_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-shell-reclaim-mir");
    let source = arg_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the argument shell reclamation fixture"
    );
}

#[test]
fn bootstrap_arg_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-shell-reclaim-asm");
    let source = arg_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the argument shell reclamation fixture"
    );
}

#[test]
fn bootstrap_arg_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("arg-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_arg_shell_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&arg_shell_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the argument shell reclamation fixture"
    );
}

#[test]
fn bootstrap_arg_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-shell-reclaim-run");
    let source = arg_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARG_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARG_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_arg_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-shell-reclaim-deterministic");
    let source = arg_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_arg_shell_reclaim_releases_shells_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("arg-shell-reclaim-memory");
    let source = arg_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M passes each pass a four-element array literal by value. Without
    // argument shell reclamation the caller's shell and buffer leak (about
    // 240 MiB) and exceed 128 MiB; releasing them after the call keeps the
    // run under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C forty-seventh slice: nested array element shell reclamation
// ---------------------------------------------------------------------------

fn nested_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_shell_reclaim.tess")
}

fn nested_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_shell_reclaim_memory.tess")
}

const NESTED_SHELL_RECLAIM_OUTPUT: &str = "literal 2 2 3\nborrow 2 4\n\
mixed 6 7 2\npushed 2 5 10\ncow 2 2 3 1\nslice 2 1 2\nrepeat 3 5 4\n\
words 2 2 c\nmaps 2 11 22\ncalled 2 1 2\nfirst 2 2\niter 10\ndone\n";

#[test]
fn bootstrap_nested_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-shell-reclaim-mir");
    let source = nested_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-shell-reclaim-asm");
    let source = nested_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("nested-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver("m23c_selfcheck_nested_shell_reclaim_win64.tess", &driver);
    let actual = run_driver(&driver);
    let expected =
        reference_asm_for_target(&nested_shell_reclaim_fixture(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-shell-reclaim-run");
    let source = nested_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_nested_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-shell-reclaim-deterministic");
    let source = nested_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_shell_reclaim_releases_shells_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-shell-reclaim-memory");
    let source = nested_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M nested literals each keep one outer shell/buffer and two inner
    // shells/buffers (about 192 bytes). Without element-shell reclamation the
    // run exceeds 128 MiB; reclaiming them keeps it under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 9000006000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C 48th slice: struct field / enum payload array shell reclamation
// ---------------------------------------------------------------------------

fn struct_enum_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_array_shell_reclaim.tess")
}

fn struct_enum_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_array_shell_reclaim_memory.tess")
}

const STRUCT_ENUM_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "field 3 3 7\nborrow 2 5 4\n\
push 3 8 9\nwords 2 b\ngrid 2 2 3\nmixed 11 13 2\nnode 2 15\nempty\noption 2 16\n\
result 1 18\nborrow payload 2 19\nreassign 2 23 2\nalias 24 3 24\ncall 51 4\n\
assign 2 5\ndone\n";

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-array-shell-reclaim-mir");
    let source = struct_enum_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the struct/enum array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-array-shell-reclaim-asm");
    let source = struct_enum_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the struct/enum array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("struct-enum-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_struct_enum_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &struct_enum_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the struct/enum array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-array-shell-reclaim-run");
    let source = struct_enum_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STRUCT_ENUM_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        STRUCT_ENUM_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-array-shell-reclaim-deterministic");
    let source = struct_enum_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("struct-enum-array-shell-reclaim-memory");
    let source = struct_enum_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 3M iterations each keep one struct object, one enum object, two shells
    // and two buffers (about 150 bytes). Without field/payload shell
    // reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 18000012000000\n"
    );
}

fn nested_struct_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_struct_array_shell_reclaim.tess")
}

fn nested_struct_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_struct_array_shell_reclaim_memory.tess")
}

const NESTED_STRUCT_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "ss 3 7 9\nsf 2 5 6\n\
es 9 2 8\nee 2 11\nws 2 b\nmg 11 13\nborrow 13 12\nalias 16 15\nassign 23 2\n\
return 25 1 24\nreassign 32 31\ndone\n";

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-struct-array-shell-reclaim-mir");
    let source = nested_struct_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested struct array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-struct-array-shell-reclaim-asm");
    let source = nested_struct_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested struct array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("nested-struct-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_struct_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_struct_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested struct array shell reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-struct-array-shell-reclaim-run");
    let source = nested_struct_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_STRUCT_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_STRUCT_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-struct-array-shell-reclaim-deterministic");
    let source = nested_struct_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-struct-array-shell-reclaim-memory");
    let source = nested_struct_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each keep three nested array shells and buffers (about
    // 192 bytes). Without nested shell reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

fn nested_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reclaim.tess")
}

fn nested_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reclaim_memory.tess")
}

const NESTED_OBJECT_RECLAIM_OUTPUT: &str = "unread 3 3\nread 4 5 6\nplain 8 8\n\
option 9 10\nholder 13\nmatch 14 15 16\nwrapper 17 18\nborrow 19 20 21\n\
return 24 25 22\nreassign 28 28\ndeep 31\ndone\n";

#[test]
fn bootstrap_nested_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reclaim-mir");
    let source = nested_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reclaim-asm");
    let source = nested_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("nested-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_object_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_object_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_nested_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reclaim-run");
    let source = nested_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_nested_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reclaim-deterministic");
    let source = nested_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_object_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reclaim-memory");
    let source = nested_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each build a 20-field nested struct that is never read.
    // Without nested block reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn deep_nested_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("deep_nested_object_reclaim.tess")
}

fn deep_nested_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("deep_nested_object_reclaim_memory.tess")
}

const DEEP_NESTED_OBJECT_RECLAIM_OUTPUT: &str = "two 4\narrays 9\nenum 7\n\
option\nresult\nread 14 12 15\nmatch 16 17 18\nreturn 19 20\nreassign 30\n\
borrow 31 32 34\nassign 41 40\ndone\n";

#[test]
fn bootstrap_deep_nested_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("deep-nested-object-reclaim-mir");
    let source = deep_nested_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the deep nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_deep_nested_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("deep-nested-object-reclaim-asm");
    let source = deep_nested_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the deep nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_deep_nested_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("deep-nested-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_deep_nested_object_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &deep_nested_object_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the deep nested object reclamation fixture"
    );
}

#[test]
fn bootstrap_deep_nested_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("deep-nested-object-reclaim-run");
    let source = deep_nested_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DEEP_NESTED_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DEEP_NESTED_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_deep_nested_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("deep-nested-object-reclaim-deterministic");
    let source = deep_nested_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_deep_nested_object_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("deep-nested-object-reclaim-memory");
    let source = deep_nested_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each build a three-level nested graph that is never read.
    // Without deep nested block reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

// ---------------------------------------------------------------------------
// M23C 52nd slice: nested object slots across whole-value reassignment
// ---------------------------------------------------------------------------

fn nested_object_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reassign.tess")
}

fn nested_object_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reassign_memory.tess")
}

const NESTED_OBJECT_REASSIGN_OUTPUT: &str = "plain 8\narrays 19\nenum 25\n\
option\nresult\nescaped-old 36 34 41\nassign-old 52\nborrow 53 54 60\n\
new-read 67 65 68\nmatch 72 73 74\nloop 30\nouter-loop 25\ndone\n";

#[test]
fn bootstrap_nested_object_reassign_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-mir");
    let source = nested_object_reassign_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested object reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_object_reassign_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-asm");
    let source = nested_object_reassign_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested object reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_object_reassign_win64_asm_matches_reference() {
    let dir = temp_dir("nested-object-reassign-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_object_reassign_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_object_reassign_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested object reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_object_reassign_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-run");
    let source = nested_object_reassign_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_OBJECT_REASSIGN_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_OBJECT_REASSIGN_OUTPUT
    );
}

#[test]
fn bootstrap_nested_object_reassign_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-deterministic");
    let source = nested_object_reassign_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_object_reassign_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-memory");
    let source = nested_object_reassign_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each reassign a three-level nested graph that is never
    // read. Without nested slot release/re-registration the run exceeds
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C 53rd slice: nested object slots across direct field assignment
// ---------------------------------------------------------------------------

fn nested_field_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_reassign.tess")
}

fn nested_field_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_reassign_memory.tess")
}

const NESTED_FIELD_REASSIGN_OUTPUT: &str = "basic 4 7 5\narrays 16 3\nenum 23 24\n\
option 28 29\nresult 33 34\nescaped-old 37 35 38\nborrow 44 42 48\n\
deep 53 54 52\nloop 25\nouter-loop 10\nnew-read 61 59 58\npair 71 68 73\ndone\n";

#[test]
fn bootstrap_nested_field_reassign_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-mir");
    let source = nested_field_reassign_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested field reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_reassign_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-asm");
    let source = nested_field_reassign_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested field reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_reassign_win64_asm_matches_reference() {
    let dir = temp_dir("nested-object-reassign-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_field_reassign_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_field_reassign_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested field reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_reassign_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-run");
    let source = nested_field_reassign_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_FIELD_REASSIGN_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_FIELD_REASSIGN_OUTPUT
    );
}

#[test]
fn bootstrap_nested_field_reassign_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-deterministic");
    let source = nested_field_reassign_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_field_reassign_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-object-reassign-memory");
    let source = nested_field_reassign_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each replace a three-level nested graph stored in a
    // struct field. Without field-level slot release/re-registration the run
    // exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C 54th slice: nested object slots across nested-path field assignment
// ---------------------------------------------------------------------------

fn nested_field_path_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_path_reassign.tess")
}

fn nested_field_path_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_path_reassign_memory.tess")
}

const NESTED_FIELD_PATH_REASSIGN_OUTPUT: &str = "basic 5 6 4\narrays 12 2 2\n\
deep4 8\npair 71 68\nparent 9 7\nnested-new 80 79 5\noption 23 24\n\
escaped-old 35 36 39\nborrow 42 42 48\ncall 9 10\nborrowed-parent 54 54\n\
outer-loop 4\nloop 25\ncompound 6\ndone\n";

#[test]
fn bootstrap_nested_field_path_reassign_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-path-reassign-mir");
    let source = nested_field_path_reassign_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested field path reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_path_reassign_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-path-reassign-asm");
    let source = nested_field_path_reassign_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested field path reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_path_reassign_win64_asm_matches_reference() {
    let dir = temp_dir("nested-field-path-reassign-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_field_path_reassign_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_field_path_reassign_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested field path reassignment fixture"
    );
}

#[test]
fn bootstrap_nested_field_path_reassign_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-path-reassign-run");
    let source = nested_field_path_reassign_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_FIELD_PATH_REASSIGN_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_FIELD_PATH_REASSIGN_OUTPUT
    );
}

#[test]
fn bootstrap_nested_field_path_reassign_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-path-reassign-deterministic");
    let source = nested_field_path_reassign_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_field_path_reassign_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-path-reassign-memory");
    let source = nested_field_path_reassign_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop-scoped iterations each replace a nested path with a fresh
    // constructor and release the tree at scope exit. Without nested-path
    // slot release/re-registration the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-fifth slice: slot-precise nested object escape marking
// ---------------------------------------------------------------------------

fn nested_field_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_escape.tess")
}

fn nested_field_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_escape_memory.tess")
}

const NESTED_FIELD_ESCAPE_OUTPUT: &str = "read 1 2 8\naddr 21 25 14\n\
return 20 21\nreplace 30 38 34\nscalar 44\noption 50 52\n\
siblings 60 64 61\ncall 70 74 71\nmatch 80 done\ndone\n";

#[test]
fn bootstrap_nested_field_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-escape-mir");
    let source = nested_field_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested field escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-escape-asm");
    let source = nested_field_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested field escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_escape_win64_asm_matches_reference() {
    let dir = temp_dir("nested-field-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_field_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_field_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested field escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-escape-run");
    let source = nested_field_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_FIELD_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_FIELD_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_nested_field_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-escape-deterministic");
    let source = nested_field_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_field_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-escape-memory");
    let source = nested_field_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop-scoped iterations each read `r.mid.leaf` into an alias and
    // `r.mid.tag` (scalar). Only the aliased leaf leaks; the root, parent and
    // sibling bulk objects must release every pass or the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 999999000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-sixth slice: payload-slot precise enum match escape marking
// ---------------------------------------------------------------------------

fn match_payload_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("match_payload_escape.tess")
}

fn match_payload_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("match_payload_escape_memory.tess")
}

const MATCH_PAYLOAD_ESCAPE_OUTPUT: &str = "pair 1 2\noption 5 6\n\
result 7 8\nnested 9 10\nnested-wild\nallwild\nscalar 17\n\
field 20 21 24\npath 26 27 28\nquad 31 32\ncall 90 91\ndone\n";

#[test]
fn bootstrap_match_payload_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("match-payload-escape-mir");
    let source = match_payload_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the match payload escape fixture"
    );
}

#[test]
fn bootstrap_match_payload_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("match-payload-escape-asm");
    let source = match_payload_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the match payload escape fixture"
    );
}

#[test]
fn bootstrap_match_payload_escape_win64_asm_matches_reference() {
    let dir = temp_dir("match-payload-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_match_payload_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &match_payload_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the match payload escape fixture"
    );
}

#[test]
fn bootstrap_match_payload_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("match-payload-escape-run");
    let source = match_payload_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MATCH_PAYLOAD_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MATCH_PAYLOAD_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_match_payload_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("match-payload-escape-deterministic");
    let source = match_payload_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_match_payload_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("match-payload-escape-memory");
    let source = match_payload_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop-scoped iterations each bind only the Leaf payload of a three
    // payload enum; both sibling Bulk payloads and the root must release every
    // pass or the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-seventh slice: borrow-root `&r` nested object escape marking
// ---------------------------------------------------------------------------

fn borrow_root_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("borrow_root_escape.tess")
}

fn borrow_root_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("borrow_root_escape_memory.tess")
}

const BORROW_ROOT_ESCAPE_OUTPUT: &str = "basic 111 222 7228\n\
mut 10 11 32\nfield 41 45 27\nreplace 30 31 38\n\
reassign 40 41 48 55\ndeep 62 63 8\nenum 70 71 11\ndone\n";

#[test]
fn bootstrap_borrow_root_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("borrow-root-escape-mir");
    let source = borrow_root_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the borrow root escape fixture"
    );
}

#[test]
fn bootstrap_borrow_root_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("borrow-root-escape-asm");
    let source = borrow_root_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the borrow root escape fixture"
    );
}

#[test]
fn bootstrap_borrow_root_escape_win64_asm_matches_reference() {
    let dir = temp_dir("borrow-root-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_borrow_root_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &borrow_root_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the borrow root escape fixture"
    );
}

#[test]
fn bootstrap_borrow_root_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("borrow-root-escape-run");
    let source = borrow_root_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, BORROW_ROOT_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        BORROW_ROOT_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_borrow_root_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("borrow-root-escape-deterministic");
    let source = borrow_root_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_borrow_root_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("borrow-root-escape-memory");
    let source = borrow_root_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop-scoped iterations construct a large root and borrow it through
    // `&r` to return a tiny leaf alias. The root block must still release
    // every pass; only the borrowed leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-eighth slice: Option/Result payload extraction escape marking
// ---------------------------------------------------------------------------

fn payload_extract_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_escape.tess")
}

fn payload_extract_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_escape_memory.tess")
}

const PAYLOAD_EXTRACT_ESCAPE_OUTPUT: &str = "try-opt 100 101\n\
try-res 110 111\ntry-field 120 121\ntry-res-field 130 131\n\
try-deep 140 141\nunwrap-opt 150 151\nunwrap-field 160 161\n\
unwrap-err 170 171\nunwrap-err-field 180 181\nunwrap-deep 190 191\ndone\n";

#[test]
fn bootstrap_payload_extract_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-escape-mir");
    let source = payload_extract_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload extract escape fixture"
    );
}

#[test]
fn bootstrap_payload_extract_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-escape-asm");
    let source = payload_extract_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload extract escape fixture"
    );
}

#[test]
fn bootstrap_payload_extract_escape_win64_asm_matches_reference() {
    let dir = temp_dir("payload-extract-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_extract_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_extract_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload extract escape fixture"
    );
}

#[test]
fn bootstrap_payload_extract_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-escape-run");
    let source = payload_extract_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_EXTRACT_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_EXTRACT_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_payload_extract_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-escape-deterministic");
    let source = payload_extract_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_extract_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-escape-memory");
    let source = payload_extract_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 500k loop iterations each construct a 64-field holder with a tiny Leaf
    // payload and extract it through a field path via `unwrap` / `?`. The
    // holder root and enum block must release every pass; only the extracted
    // leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 249999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-ninth slice: call-argument / method-receiver nested field escape
// ---------------------------------------------------------------------------

fn call_arg_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_escape.tess")
}

fn call_arg_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_escape_memory.tess")
}

const CALL_ARG_ESCAPE_OUTPUT: &str = "fn 3 8\nenum 21 14\nctor 41 27\n\
method 60 62 34\nmarg 182 47 57\nroot 67\nmap 70 73\ndone\n";

#[test]
fn bootstrap_call_arg_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-escape-mir");
    let source = call_arg_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the call arg escape fixture"
    );
}

#[test]
fn bootstrap_call_arg_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-escape-asm");
    let source = call_arg_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the call arg escape fixture"
    );
}

#[test]
fn bootstrap_call_arg_escape_win64_asm_matches_reference() {
    let dir = temp_dir("call-arg-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_call_arg_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &call_arg_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the call arg escape fixture"
    );
}

#[test]
fn bootstrap_call_arg_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-escape-run");
    let source = call_arg_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CALL_ARG_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CALL_ARG_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_call_arg_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-escape-deterministic");
    let source = call_arg_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_call_arg_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-escape-memory");
    let source = call_arg_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and pass `r.mid.leaf` by value. The root and siblings must
    // release every pass; only the passed leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 999999000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixtieth slice: container/aggregate nested object field escape
// ---------------------------------------------------------------------------

fn container_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("container_escape.tess")
}

fn container_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("container_escape_memory.tess")
}

const CONTAINER_ESCAPE_OUTPUT: &str = "array 3 8\nrepeat 21 17\nstruct 41 24\n\
index 61 37\npush 81 47\nset 101 57\nfield 121 68\nmap 70 73\ndone\n";

#[test]
fn bootstrap_container_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("container-escape-mir");
    let source = container_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the container escape fixture"
    );
}

#[test]
fn bootstrap_container_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("container-escape-asm");
    let source = container_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the container escape fixture"
    );
}

#[test]
fn bootstrap_container_escape_win64_asm_matches_reference() {
    let dir = temp_dir("container-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_container_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &container_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the container escape fixture"
    );
}

#[test]
fn bootstrap_container_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("container-escape-run");
    let source = container_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CONTAINER_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CONTAINER_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_container_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("container-escape-deterministic");
    let source = container_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_container_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("container-escape-memory");
    let source = container_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and store `r.mid.leaf` into a struct literal field and an array
    // literal element. The root and siblings must release every pass; only the
    // stored leaves leak under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1499998500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-first slice: non-replaced nested field write target escape
// ---------------------------------------------------------------------------

fn nested_field_write_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_write_escape.tess")
}

fn nested_field_write_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_write_escape_memory.tess")
}

const NESTED_FIELD_WRITE_ESCAPE_OUTPUT: &str = "direct 3 10\nnested 23 47\n\
binding 77 37\ncall 97 44\nfresh 117 56\nmap 60 63\ndone\n";

#[test]
fn bootstrap_nested_field_write_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-write-escape-mir");
    let source = nested_field_write_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested field write escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_write_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-write-escape-asm");
    let source = nested_field_write_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested field write escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_write_escape_win64_asm_matches_reference() {
    let dir = temp_dir("nested-field-write-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_field_write_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_field_write_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested field write escape fixture"
    );
}

#[test]
fn bootstrap_nested_field_write_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-write-escape-run");
    let source = nested_field_write_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_FIELD_WRITE_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_FIELD_WRITE_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_nested_field_write_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-write-escape-deterministic");
    let source = nested_field_write_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_field_write_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-field-write-escape-memory");
    let source = nested_field_write_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and overwrite `r.mid.leaf` with a borrowed field projection. The
    // root, parent and siblings must release every pass; only the overwritten
    // old leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2500004500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-second slice: copy-only field projection escape shortcut
// ---------------------------------------------------------------------------

fn copy_field_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("copy_field_escape.tess")
}

fn copy_field_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("copy_field_escape_memory.tess")
}

const COPY_FIELD_ESCAPE_OUTPUT: &str = "call 5 42 9\nmethod 16 17 16\n\
struct 5 10 17 15\narrays 2 5 5 74\nassign 7 40 7 33\nroot 4 46 84\ndone\n";

#[test]
fn bootstrap_copy_field_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("copy-field-escape-mir");
    let source = copy_field_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the copy field escape fixture"
    );
}

#[test]
fn bootstrap_copy_field_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("copy-field-escape-asm");
    let source = copy_field_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the copy field escape fixture"
    );
}

#[test]
fn bootstrap_copy_field_escape_win64_asm_matches_reference() {
    let dir = temp_dir("copy-field-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_copy_field_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &copy_field_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the copy field escape fixture"
    );
}

#[test]
fn bootstrap_copy_field_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("copy-field-escape-run");
    let source = copy_field_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, COPY_FIELD_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        COPY_FIELD_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_copy_field_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("copy-field-escape-deterministic");
    let source = copy_field_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_copy_field_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("copy-field-escape-memory");
    let source = copy_field_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with String/function-pointer
    // fields and several sibling Bulk objects and pass/store those copy-only
    // field projections. The root and siblings must release every pass under
    // the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000007000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-third slice: Map-carrying field projection snapshot escape
// ---------------------------------------------------------------------------

fn map_field_projection_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_field_projection_escape.tess")
}

fn map_field_projection_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_field_projection_escape_memory.tess")
}

const MAP_FIELD_PROJECTION_ESCAPE_OUTPUT: &str = "direct 2 105 2 2 2\ndirect-sibling 2 1 2 10 2\nreset-before 2\nreset-after 2 400\nnested 2 12\nmaps 2 9\nobject 14 2\nopt 2 10\nchoice 2\ndone\n";

#[test]
fn bootstrap_map_field_projection_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-field-projection-escape-mir");
    let source = map_field_projection_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map field projection escape fixture"
    );
}

#[test]
fn bootstrap_map_field_projection_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-field-projection-escape-asm");
    let source = map_field_projection_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map field projection escape fixture"
    );
}

#[test]
fn bootstrap_map_field_projection_escape_win64_asm_matches_reference() {
    let dir = temp_dir("map-field-projection-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_field_projection_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_field_projection_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map field projection escape fixture"
    );
}

#[test]
fn bootstrap_map_field_projection_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-field-projection-escape-run");
    let source = map_field_projection_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_FIELD_PROJECTION_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_FIELD_PROJECTION_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_map_field_projection_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-field-projection-escape-deterministic");
    let source = map_field_projection_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_field_projection_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-field-projection-escape-memory");
    let source = map_field_projection_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with shared Map fields and
    // large sibling nested objects and pass `r.m` / `r.inner.m` field
    // projections. Only the aliased Map snapshot references leak; the root
    // block and nested siblings must release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2499999500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-fourth slice: generic call argument escape marking
// ---------------------------------------------------------------------------
fn generic_call_arg_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_call_arg_escape.tess")
}

fn generic_call_arg_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_call_arg_escape_memory.tess")
}

const GENERIC_CALL_ARG_ESCAPE_OUTPUT: &str = "free 3 3 14 10\nassoc 5 6 17 11\nimpl 7 9 20 12\nfield 9 10 16\nmap 2 110\nmethod 3 3296\nreset 2 42 44\ndone\n";

#[test]
fn bootstrap_generic_call_arg_escape_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-call-arg-escape-mir");
    let source = generic_call_arg_escape_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic call argument escape fixture"
    );
}

#[test]
fn bootstrap_generic_call_arg_escape_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-call-arg-escape-asm");
    let source = generic_call_arg_escape_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic call argument escape fixture"
    );
}

#[test]
fn bootstrap_generic_call_arg_escape_win64_asm_matches_reference() {
    let dir = temp_dir("generic-call-arg-escape-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_call_arg_escape_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_call_arg_escape_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic call argument escape fixture"
    );
}

#[test]
fn bootstrap_generic_call_arg_escape_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-call-arg-escape-run");
    let source = generic_call_arg_escape_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_CALL_ARG_ESCAPE_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_CALL_ARG_ESCAPE_OUTPUT
    );
}

#[test]
fn bootstrap_generic_call_arg_escape_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-call-arg-escape-deterministic");
    let source = generic_call_arg_escape_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_call_arg_escape_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-call-arg-escape-memory");
    let source = generic_call_arg_escape_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M loop iterations each construct a Root with a shared Map field and
    // three large nested Leaf siblings and pass `r.m` through a generic free
    // function. The aliased Map snapshot escapes while the root block and
    // sibling nested objects release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000001000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-fifth slice: array field/index projection return copies the shell
// ---------------------------------------------------------------------------
fn array_field_return_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_field_return.tess")
}

fn array_field_return_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_field_return_memory.tess")
}

const ARRAY_FIELD_RETURN_OUTPUT: &str = "arr 3 1 2 3\nparen 2 3 5\nmatrix 2 13 14\ninner 3 47 48 49\nwords 3 one two three\ndone\n";

#[test]
fn bootstrap_array_field_return_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-field-return-mir");
    let source = array_field_return_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array field return fixture"
    );
}

#[test]
fn bootstrap_array_field_return_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-field-return-asm");
    let source = array_field_return_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array field return fixture"
    );
}

#[test]
fn bootstrap_array_field_return_win64_asm_matches_reference() {
    let dir = temp_dir("array-field-return-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_field_return_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_field_return_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array field return fixture"
    );
}

#[test]
fn bootstrap_array_field_return_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-field-return-run");
    let source = array_field_return_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_FIELD_RETURN_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_FIELD_RETURN_OUTPUT
    );
}

#[test]
fn bootstrap_array_field_return_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-field-return-deterministic");
    let source = array_field_return_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_field_return_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-field-return-memory");
    let source = array_field_return_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 500k loop iterations each construct a loop-local Root with four large
    // nested Leaf siblings and return the `arr` field projection. The returned
    // shell is cloned before the root releases; the root block, nested objects
    // and sibling array shells release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 250001000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-sixth slice: Option/Result payload-array extraction return copies
// the shell
// ---------------------------------------------------------------------------
fn array_payload_return_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_payload_return.tess")
}

fn array_payload_return_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_payload_return_memory.tess")
}

const ARRAY_PAYLOAD_RETURN_OUTPUT: &str = "unwrap 3 1 2 3\nok 2 12 13\nerr 3 23 24 25\nparen 2 34 35\nfield 3 45 46 47\nfielderr 3 256 257 258\nnested 2 7 8 10\nwords 3 alpha beta gamma\nsibling 3 69 70 71\ndone\n";

#[test]
fn bootstrap_array_payload_return_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-payload-return-mir");
    let source = array_payload_return_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array payload return fixture"
    );
}

#[test]
fn bootstrap_array_payload_return_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-payload-return-asm");
    let source = array_payload_return_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array payload return fixture"
    );
}

#[test]
fn bootstrap_array_payload_return_win64_asm_matches_reference() {
    let dir = temp_dir("array-payload-return-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_payload_return_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_payload_return_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array payload return fixture"
    );
}

#[test]
fn bootstrap_array_payload_return_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-payload-return-run");
    let source = array_payload_return_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_PAYLOAD_RETURN_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_PAYLOAD_RETURN_OUTPUT
    );
}

#[test]
fn bootstrap_array_payload_return_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-payload-return-deterministic");
    let source = array_payload_return_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_payload_return_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-payload-return-memory");
    let source = array_payload_return_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 500k loop iterations each construct a loop-local Option<[Int]> and
    // return the payload array through unwrap(). The shell is cloned before
    // the Option releases its payload shell every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 500004000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-seventh slice: direct call/method result array shells are owned
// and released by bindings/temporaries
// ---------------------------------------------------------------------------
fn call_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_array_shell_reclaim.tess")
}

fn call_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_array_shell_reclaim_memory.tess")
}

const CALL_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "call 3 1 2 3\nparen 3 4\nforward 3 7 9\narg 6\nslice 2 20 30\nsplit 3 red blue\nkeys 2 2\nmethod 2 5 6\nunwrap 2 11\nlambda 3 20\nloop 8\niter 33\nreassign 53\ndone\n";

#[test]
fn bootstrap_call_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-array-shell-reclaim-mir");
    let source = call_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_call_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-array-shell-reclaim-asm");
    let source = call_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_call_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("call-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_call_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &call_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_call_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-array-shell-reclaim-run");
    let source = call_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CALL_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CALL_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_call_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-array-shell-reclaim-deterministic");
    let source = call_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_call_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-array-shell-reclaim-memory");
    let source = call_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1.2M iterations each take over a direct call result shell and a method
    // slice shell; releasing both shells and buffer references keeps the run
    // under the 128 MiB cap (the old call-result boundary leaked about 210 MiB).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1440007200000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-eighth slice: lambda array parameters clone values and indirect
// function-pointer call results/argument temporaries are reclaimed
// ---------------------------------------------------------------------------
fn indirect_call_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("indirect_call_array_shell_reclaim.tess")
}

fn indirect_call_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("indirect_call_array_shell_reclaim_memory.tess")
}

const INDIRECT_CALL_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "call 3 1 2 3\nparen 3 4\nreassign 3 50\nid 3 7 9\nclone 2 20 3 30\narg 6\niter 33\nparam 3\nafter 2 20\nloop 6\ndone\n";

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("indirect-call-array-shell-reclaim-mir");
    let source = indirect_call_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the indirect call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("indirect-call-array-shell-reclaim-asm");
    let source = indirect_call_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the indirect call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("indirect-call-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_indirect_call_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &indirect_call_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the indirect call array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("indirect-call-array-shell-reclaim-run");
    let source = indirect_call_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, INDIRECT_CALL_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        INDIRECT_CALL_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("indirect-call-array-shell-reclaim-deterministic");
    let source = indirect_call_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("indirect-call-array-shell-reclaim-memory");
    let source = indirect_call_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1.2M iterations each bind an indirect call result, pass a call result to
    // an indirect call, and return an array parameter from a lambda; taking
    // over result shells, releasing argument temporaries and cloning lambda
    // parameters keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2160012600000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-ninth slice: Option/Result payload extraction and `?` array shell
// ownership is precise
// ---------------------------------------------------------------------------
fn payload_extract_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_array_shell_reclaim.tess")
}

fn payload_extract_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_array_shell_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "user-unwrap 3 5 6 7\nuser-err 2 7 8\nparen 3 5\nreassign 3 5 7\narg 12\niter 6\ntemp-some 3 11 13\ntry-temp 33\ntry-res 12\nlocal 7\nfield 49\ncall 36 45\nmap 8\nwords 2 alpha beta\ndone\n";

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-array-shell-reclaim-mir");
    let source = payload_extract_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload extract array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-array-shell-reclaim-asm");
    let source = payload_extract_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload extract array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("payload-extract-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_extract_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_extract_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload extract array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-array-shell-reclaim-run");
    let source = payload_extract_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_EXTRACT_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_EXTRACT_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-array-shell-reclaim-deterministic");
    let source = payload_extract_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-array-shell-reclaim-memory");
    let source = payload_extract_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each bind a user `unwrap` result and a fresh temporary
    // `some([...]).unwrap()` payload of 32-element arrays; taking over the
    // caller-owned shells and releasing them on scope exit keeps the run
    // under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000124000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C seventieth slice: conservative Option/Result payload extraction
// bindings reclaim their cloned array shells
// ---------------------------------------------------------------------------
fn payload_extract_clone_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_clone_shell_reclaim.tess")
}

fn payload_extract_clone_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_clone_shell_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_CLONE_SHELL_RECLAIM_OUTPUT: &str = "user-unwrap 3 5 7\nuser-err 2 8\nlocal 9\nlocal-err 13\ntry-local 19\nfield 27\ncall 73\nparen 35\nreassign 41\nnested 28\nstring 11\nmap 12\nagg 28\ntemp 3 20 22\ndone\n";

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-mir");
    let source = payload_extract_clone_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload extract clone shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-asm");
    let source = payload_extract_clone_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload extract clone shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("payload-extract-clone-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_extract_clone_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_extract_clone_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload extract clone shell reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-run");
    let source = payload_extract_clone_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_EXTRACT_CLONE_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_EXTRACT_CLONE_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-deterministic");
    let source = payload_extract_clone_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-memory");
    let source = payload_extract_clone_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each bind a local `Option`/`Result` unwrap, a field
    // projection unwrap and a local `?` payload of 32-element arrays; releasing
    // the cloned shells on scope exit keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000248000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-first slice: discarded owned array temporaries in expression
// statements reclaim their 16-byte shells and buffer references
// ---------------------------------------------------------------------------
fn discarded_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_array_shell_reclaim.tess")
}

fn discarded_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_array_shell_reclaim_memory.tess")
}

const DISCARDED_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "literals ok\ncalls 6\nfresh ok\ncomposites ok\nborrow 3 23\nprojection 31 42 7\nlocal 2\nlocal-err 2\ntry 2\nuser 3 11\ndone\n";

#[test]
fn bootstrap_discarded_array_shell_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-array-shell-reclaim-mir");
    let source = discarded_array_shell_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the discarded array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-array-shell-reclaim-asm");
    let source = discarded_array_shell_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the discarded array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("discarded-array-shell-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_discarded_array_shell_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &discarded_array_shell_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the discarded array shell reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-array-shell-reclaim-run");
    let source = discarded_array_shell_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DISCARDED_ARRAY_SHELL_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DISCARDED_ARRAY_SHELL_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-array-shell-reclaim-deterministic");
    let source = discarded_array_shell_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-array-shell-reclaim-memory");
    let source = discarded_array_shell_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each discard a direct call result and an array literal of
    // 32 elements in expression statements; releasing the 16-byte shells and
    // buffer references immediately keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000 32\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-second slice: discarded fresh struct/enum constructor
// temporaries in expression statements release their object blocks, array
// shells, nested trees and Map snapshots
// ---------------------------------------------------------------------------
fn discarded_object_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_object_temp_reclaim.tess")
}

fn discarded_object_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_object_temp_reclaim_memory.tess")
}

const DISCARDED_OBJECT_TEMP_RECLAIM_OUTPUT: &str = "map 7 box 7 8\ndone\n";

#[test]
fn bootstrap_discarded_object_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-object-temp-reclaim-mir");
    let source = discarded_object_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the discarded object temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-object-temp-reclaim-asm");
    let source = discarded_object_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the discarded object temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("discarded-object-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_discarded_object_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &discarded_object_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the discarded object temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-object-temp-reclaim-run");
    let source = discarded_object_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DISCARDED_OBJECT_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DISCARDED_OBJECT_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-object-temp-reclaim-deterministic");
    let source = discarded_object_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-object-temp-reclaim-memory");
    let source = discarded_object_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each discard a fresh struct literal and an enum payload
    // constructor carrying a 32-element array; releasing the blocks, shells
    // and buffer references immediately keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-third slice: discarded fresh object payloads extracted
// from temporary Option/Result constructors in expression statements release
// their payload blocks, array shells, nested trees and Map snapshots
// ---------------------------------------------------------------------------
fn discarded_payload_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_object_reclaim.tess")
}

fn discarded_payload_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_object_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_OBJECT_RECLAIM_OUTPUT: &str = "fresh ok\nnested ok\nmap 7\nlocal 9 51\nkeep 11 12\ntry 13\ndone\n";

#[test]
fn bootstrap_discarded_payload_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-object-reclaim-mir");
    let source = discarded_payload_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the discarded payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-object-reclaim-asm");
    let source = discarded_payload_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the discarded payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("discarded-payload-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_discarded_payload_object_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &discarded_payload_object_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the discarded payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-object-reclaim-run");
    let source = discarded_payload_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DISCARDED_PAYLOAD_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DISCARDED_PAYLOAD_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-object-reclaim-deterministic");
    let source = discarded_payload_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-object-reclaim-memory");
    let source = discarded_payload_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each discard a fresh struct payload extracted from a
    // temporary Option constructor carrying a 32-element array; releasing the
    // payload block, array shell and buffer reference immediately keeps the
    // run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-fourth slice: discarded temporary Option/Result payload
// extractions in expression statements release the outer temporary enum block
// after the payload cleanups
// ---------------------------------------------------------------------------
fn discarded_payload_enum_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_enum_temp_reclaim.tess")
}

fn discarded_payload_enum_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_enum_temp_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_ENUM_TEMP_RECLAIM_OUTPUT: &str =
    "fresh ok\nnested ok\narray 31\nkeep 9 7\ntry ok\nlocal 15 16\ndone\n";

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-mir");
    let source = discarded_payload_enum_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the discarded payload enum temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-asm");
    let source = discarded_payload_enum_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the discarded payload enum temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_discarded_payload_enum_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &discarded_payload_enum_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the discarded payload enum temp reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-run");
    let source = discarded_payload_enum_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DISCARDED_PAYLOAD_ENUM_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DISCARDED_PAYLOAD_ENUM_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-deterministic");
    let source = discarded_payload_enum_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-memory");
    let source = discarded_payload_enum_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 4M iterations each discard two fresh scalar Option payload extractions;
    // releasing the outer 16-byte enum blocks (32-byte allocator blocks) keeps
    // the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-fifth slice: discarded temporary Option/Result payload
// extractions with Map payloads release the constructor-owned Map reference
// before the outer temporary enum block is freed
// ---------------------------------------------------------------------------
fn discarded_payload_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_map_reclaim.tess")
}

fn discarded_payload_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_map_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_MAP_RECLAIM_OUTPUT: &str =
    "fresh ok\nkeep 7\ntry 4\nlocal 19\ndone\n";

#[test]
fn bootstrap_discarded_payload_map_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-map-reclaim-mir");
    let source = discarded_payload_map_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the discarded payload map reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-map-reclaim-asm");
    let source = discarded_payload_map_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the discarded payload map reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("discarded-payload-map-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_discarded_payload_map_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &discarded_payload_map_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the discarded payload map reclaim fixture"
    );
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-map-reclaim-run");
    let source = discarded_payload_map_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DISCARDED_PAYLOAD_MAP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DISCARDED_PAYLOAD_MAP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-map-reclaim-deterministic");
    let source = discarded_payload_map_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("discarded-payload-map-reclaim-memory");
    let source = discarded_payload_map_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each discard a fresh temporary Option<Map> extraction;
    // releasing the Map reference and outer enum block keeps the run under the
    // 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-sixth slice: fresh temporary Option/Result constructor payload
// extractions yielding Map transfer the constructor's single Map reference to
// the binding/assignment/return/aggregate owner without an extra retain
// ---------------------------------------------------------------------------
fn payload_extract_map_binding_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_map_binding_reclaim.tess")
}

fn payload_extract_map_binding_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_map_binding_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_MAP_BINDING_RECLAIM_OUTPUT: &str =
    "bind 11 20\nfunc 3 4 5\nalias 70 80\nbase 70\nassign 19\nfield 21\nlocal 23\nuser 1\ndone\n";

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-map-binding-reclaim-mir");
    let source = payload_extract_map_binding_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload extract map binding reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-map-binding-reclaim-asm");
    let source = payload_extract_map_binding_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload extract map binding reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("payload-extract-map-binding-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_extract_map_binding_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_extract_map_binding_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload extract map binding reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-map-binding-reclaim-run");
    let source = payload_extract_map_binding_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_EXTRACT_MAP_BINDING_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_EXTRACT_MAP_BINDING_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-map-binding-reclaim-deterministic");
    let source = payload_extract_map_binding_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-extract-map-binding-reclaim-memory");
    let source = payload_extract_map_binding_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations each bind a fresh temporary Option<Map> extraction; taking
    // over the constructor's single reference (no extra retain) and releasing
    // it at scope exit keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-seventh slice: caller-owned temporary Map arguments (Map::new,
// returned Map calls, fresh Option/Result payload extractions) are released
// once the call returns; borrowed path/field arguments stay owned by bindings
// ---------------------------------------------------------------------------
fn call_arg_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_map_temp_reclaim.tess")
}

fn call_arg_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_map_temp_reclaim_memory.tess")
}

const CALL_ARG_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "new 1\ncall 2\nextract 2 2\nborrow 2 16\nfield 2 17\nreturn 30\nstore 0\nmethod 4 4\ndone\n";

#[test]
fn bootstrap_call_arg_map_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-map-temp-reclaim-mir");
    let source = call_arg_map_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the call arg map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-map-temp-reclaim-asm");
    let source = call_arg_map_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the call arg map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("call-arg-map-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_call_arg_map_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &call_arg_map_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the call arg map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-map-temp-reclaim-run");
    let source = call_arg_map_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CALL_ARG_MAP_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CALL_ARG_MAP_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-map-temp-reclaim-deterministic");
    let source = call_arg_map_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call-arg-map-temp-reclaim-memory");
    let source = call_arg_map_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations pass a fresh Map::new() temporary; releasing it right
    // after the borrowing call returns keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-eighth slice: caller-owned temporary Map method receivers
// (Map::new, returned Map calls, fresh Option/Result payload extractions) are
// released once the built-in Map method returns; borrowed path/field
// receivers stay owned by bindings
// ---------------------------------------------------------------------------
fn method_receiver_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_receiver_map_temp_reclaim.tess")
}

fn method_receiver_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_receiver_map_temp_reclaim_memory.tess")
}

const METHOD_RECEIVER_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "new 0\ncall 1\nextract 1 1\nget 15\nkeys 1\nmut done\nborrow 1 18\nfield 2 19\nstill 18\ndone\n";

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-receiver-map-temp-reclaim-mir");
    let source = method_receiver_map_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the method receiver map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-receiver-map-temp-reclaim-asm");
    let source = method_receiver_map_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the method receiver map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("method-receiver-map-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_method_receiver_map_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &method_receiver_map_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the method receiver map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-receiver-map-temp-reclaim-run");
    let source = method_receiver_map_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, METHOD_RECEIVER_MAP_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        METHOD_RECEIVER_MAP_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-receiver-map-temp-reclaim-deterministic");
    let source = method_receiver_map_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-receiver-map-temp-reclaim-memory");
    let source = method_receiver_map_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations call `len()` on fresh Map temporaries; releasing each
    // receiver right after the method returns keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-ninth slice: chained Map payload extraction method receivers
// free the outer temporary Option/Result enum block after the Map payload
// reference is released; borrowed/non-Map receivers stay leak-safe
// ---------------------------------------------------------------------------
fn chained_payload_receiver_enum_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("chained_payload_receiver_enum_reclaim.tess")
}

fn chained_payload_receiver_enum_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("chained_payload_receiver_enum_reclaim_memory.tess")
}

const CHAINED_PAYLOAD_RECEIVER_ENUM_RECLAIM_OUTPUT: &str =
    "len 1\nparen 1\nget 13\nkeys 1\nmut ok\nborrow 1 17\ntry 1 1\ntry ok\nuser 10\nlocal 1 1\nlocal-err 1\ndone\n";

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-mir");
    let source = chained_payload_receiver_enum_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the chained payload receiver enum reclaim fixture"
    );
}

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-asm");
    let source = chained_payload_receiver_enum_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the chained payload receiver enum reclaim fixture"
    );
}

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_chained_payload_receiver_enum_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &chained_payload_receiver_enum_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the chained payload receiver enum reclaim fixture"
    );
}

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-run");
    let source = chained_payload_receiver_enum_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CHAINED_PAYLOAD_RECEIVER_ENUM_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CHAINED_PAYLOAD_RECEIVER_ENUM_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-deterministic");
    let source = chained_payload_receiver_enum_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-memory");
    let source = chained_payload_receiver_enum_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 4M iterations run two chained payload extraction receivers; freeing each
    // outer enum block after the payload release keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 8000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eightieth slice: user-defined method calls returning Map produce
// caller-owned references; discarded temporaries, built-in Map method
// receivers and call arguments release exactly once; borrowed sources and
// non-fresh Option/Result payload extractions stay leak-safe
// ---------------------------------------------------------------------------
fn method_result_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_result_map_temp_reclaim.tess")
}

fn method_result_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_result_map_temp_reclaim_memory.tess")
}

const METHOD_RESULT_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "discard\nreceiver 1\narg 1\nlocal 1\npassed 1\nassign 1\nalias 1 1\nopt 1 1\nfield 1\ndone\n";

#[test]
fn bootstrap_method_result_map_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-result-map-temp-reclaim-mir");
    let source = method_result_map_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the method result map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_result_map_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-result-map-temp-reclaim-asm");
    let source = method_result_map_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the method result map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_result_map_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("method-result-map-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_method_result_map_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &method_result_map_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the method result map temp reclaim fixture"
    );
}

#[test]
fn bootstrap_method_result_map_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-result-map-temp-reclaim-run");
    let source = method_result_map_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, METHOD_RESULT_MAP_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        METHOD_RESULT_MAP_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_method_result_map_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-result-map-temp-reclaim-deterministic");
    let source = method_result_map_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_method_result_map_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method-result-map-temp-reclaim-memory");
    let source = method_result_map_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 4M iterations use two method-returned Map receivers and one discarded
    // method result; releasing each caller-owned reference keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 8000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eighty-first slice: fresh temporary Option/Result constructor payload
// extractions outside discarded expression statements release their outer
// temporary enum blocks after the payload word is extracted; discarded
// statements and chained receivers keep their capture paths
// ---------------------------------------------------------------------------
fn binding_payload_enum_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binding_payload_enum_reclaim.tess")
}

fn binding_payload_enum_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binding_payload_enum_reclaim_memory.tess")
}

const BINDING_PAYLOAD_ENUM_RECLAIM_OUTPUT: &str =
    "let 11\ntry 2 3 4\narg 1\nfield 16\nassign 17\nreturn 18\nchain 1\nborrow 21 21\nuser 1\ndone\n";

#[test]
fn bootstrap_binding_payload_enum_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binding-payload-enum-reclaim-mir");
    let source = binding_payload_enum_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the binding payload enum reclaim fixture"
    );
}

#[test]
fn bootstrap_binding_payload_enum_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binding-payload-enum-reclaim-asm");
    let source = binding_payload_enum_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the binding payload enum reclaim fixture"
    );
}

#[test]
fn bootstrap_binding_payload_enum_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("binding-payload-enum-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_binding_payload_enum_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &binding_payload_enum_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the binding payload enum reclaim fixture"
    );
}

#[test]
fn bootstrap_binding_payload_enum_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binding-payload-enum-reclaim-run");
    let source = binding_payload_enum_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, BINDING_PAYLOAD_ENUM_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        BINDING_PAYLOAD_ENUM_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_binding_payload_enum_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binding-payload-enum-reclaim-deterministic");
    let source = binding_payload_enum_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_binding_payload_enum_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binding-payload-enum-reclaim-memory");
    let source = binding_payload_enum_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 4M iterations bind one `unwrap` and one `?` Map payload; releasing the
    // outer temporary enum blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 16000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eighty-second slice: read-only scalar-returning built-in array methods
// (`len`/`is_empty`/`contains`) release a caller-owned temporary receiver's
// 16-byte shell and buffer reference once the method returns
// ---------------------------------------------------------------------------
fn array_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_receiver_temp_reclaim.tess")
}

fn array_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_receiver_temp_reclaim_memory.tess")
}

const ARRAY_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal 4 false true false\nnested 2\ncall 3 true 2\nextract 3 true 3\nborrow 3 true 13\ngrid 2 11 22\ndone\n";

#[test]
fn bootstrap_array_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-receiver-temp-reclaim-mir");
    let source = array_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-receiver-temp-reclaim-asm");
    let source = array_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-receiver-temp-reclaim-run");
    let source = array_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-receiver-temp-reclaim-deterministic");
    let source = array_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-receiver-temp-reclaim-memory");
    let source = array_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 4M iterations query fresh array literal receivers; releasing the
    // temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 20000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-third slice: mutable and result-returning built-in array methods
// (`push`/`set`/`pop`/`sort`/`slice`) release a caller-owned temporary
// receiver's 16-byte shell and buffer reference once the method returns
// ---------------------------------------------------------------------------
fn array_mut_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_mut_receiver_temp_reclaim.tess")
}

fn array_mut_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_mut_receiver_temp_reclaim_memory.tess")
}

const ARRAY_MUT_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal ok\npop 9\nslice 2 20\ncall 7 2\nrow 1\nextract 2\nvec 5 2 8\nmap 11 11\nborrow 2 9 2 4\ndone\n";

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-mir");
    let source = array_mut_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array mut receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-asm");
    let source = array_mut_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array mut receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-mut-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_mut_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_mut_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array mut receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-run");
    let source = array_mut_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_MUT_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_MUT_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-deterministic");
    let source = array_mut_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-memory");
    let source = array_mut_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations mutate and slice fresh array literals; releasing the
    // temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-fourth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a scalar, `String` or function pointer
// ---------------------------------------------------------------------------
fn array_get_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_receiver_temp_reclaim.tess")
}

fn array_get_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal 20 true\ncall 7\nextract 4\nstring cde ab x\nvec 5\nborrow 9 7\nnested 2 3 2\nmap 11 11\ndone\n";

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-receiver-temp-reclaim-mir");
    let source = array_get_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-receiver-temp-reclaim-asm");
    let source = array_get_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-receiver-temp-reclaim-run");
    let source = array_get_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-receiver-temp-reclaim-deterministic");
    let source = array_get_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-receiver-temp-reclaim-memory");
    let source = array_get_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read scalar elements from fresh array literals; releasing
    // the temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-fifth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a plain struct/enum object without `Map`
// leaves (buffer `elem_kind = 0` never walks element objects)
// ---------------------------------------------------------------------------
fn array_get_agg_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_agg_receiver_temp_reclaim.tess")
}

fn array_get_agg_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_agg_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 1 2\ncall 7 8\nextract 1 2\nvec 1 2\nborrow 9 10\nnested 2 3 2\nmap 11\nboxed 11 9\ndone 11 9\n";

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-mir");
    let source = array_get_agg_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-asm");
    let source = array_get_agg_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_agg_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_agg_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-run");
    let source = array_get_agg_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-deterministic");
    let source = array_get_agg_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-memory");
    let source = array_get_agg_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read plain aggregate elements from fresh array literals;
    // releasing the temporary receiver shells and buffers keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-sixth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is `Map<K, V>`; the hit payload retains the
// extracted map before the receiver buffer drops its element references
// ---------------------------------------------------------------------------
fn array_get_map_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_receiver_temp_reclaim.tess")
}

fn array_get_map_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_MAP_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 11\ncall 22\nextract 11\nvec 22\nnone true\nborrow 11\nkept 22\ndone 11\n";

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-mir");
    let source = array_get_map_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get map receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-asm");
    let source = array_get_map_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get map receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_map_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_map_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get map receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-run");
    let source = array_get_map_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_MAP_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_MAP_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-deterministic");
    let source = array_get_map_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-memory");
    let source = array_get_map_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read `Map` elements from fresh array literals; releasing
    // the temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-seventh slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a struct/enum carrying `Map` leaves; the hit
// payload retains its carried maps/array references before the receiver buffer
// releases element leaves
// ---------------------------------------------------------------------------
fn array_get_map_agg_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_agg_receiver_temp_reclaim.tess")
}

fn array_get_map_agg_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_agg_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_MAP_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 10 2\ncall 70 8\nextract 30 4\nvec 90 10\nnone true\nborrow 150 16\nenum 170\nnested 2 1\nkept 190 20\n";

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-mir");
    let source = array_get_map_agg_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get map agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-asm");
    let source = array_get_map_agg_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get map agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_map_agg_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_map_agg_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get map agg receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-run");
    let source = array_get_map_agg_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_MAP_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_MAP_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-deterministic");
    let source = array_get_map_agg_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-memory");
    let source = array_get_map_agg_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read map-carrying struct elements from fresh array
    // literals; releasing the temporary receiver shells, buffers and carried
    // maps keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C eighty-eighth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is itself an array value; the hit payload
// clones its extracted inner shell before the receiver buffer frees element
// shells
// ---------------------------------------------------------------------------
fn array_get_nested_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_nested_receiver_temp_reclaim.tess")
}

fn array_get_nested_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_nested_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_NESTED_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 2 2\ncall 2 7\nextract 2 10\nvec 2 15\nnone true\nborrow 2 23\nwords 2 c\nkept 2 26\nmaps 1 31\n";

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-mir");
    let source = array_get_nested_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get nested receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-asm");
    let source = array_get_nested_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get nested receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_nested_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_nested_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get nested receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-run");
    let source = array_get_nested_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_NESTED_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_NESTED_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-deterministic");
    let source = array_get_nested_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-memory");
    let source = array_get_nested_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read inner rows from fresh nested array literals; cloning
    // the extracted inner shell and releasing the temporary receiver shells,
    // buffers and element shells keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 15000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C eighty-ninth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is the opaque `std::json` handle `Json`
// (`elem_kind = 0`, handles never walked or freed; nodes stay process-lifetime)
// ---------------------------------------------------------------------------
fn array_get_json_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_json_receiver_temp_reclaim.tess")
}

fn array_get_json_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_json_receiver_temp_reclaim_memory.tess")
}

const ARRAY_GET_JSON_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit {\"a\":[1,2],\"b\":\"x\"}\ncall {\"a\":[1,2],\"b\":\"x\"}\nextract {\"a\":[1,2],\"b\":\"x\"}\nvec {\"a\":[1,2],\"b\":\"x\"}\nnone true\nborrow {\"a\":[1,2],\"b\":\"x\"}\nkept {\"a\":[1,2],\"b\":\"x\"}\n";

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-mir");
    let source = array_get_json_receiver_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array get JSON receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-asm");
    let source = array_get_json_receiver_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array get JSON receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_get_json_receiver_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_get_json_receiver_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array get JSON receiver temp reclaim fixture"
    );
}

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-run");
    let source = array_get_json_receiver_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_GET_JSON_RECEIVER_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_GET_JSON_RECEIVER_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-deterministic");
    let source = array_get_json_receiver_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-memory");
    let source = array_get_json_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations read Json handles from fresh temporary `[Json]` array
    // literals; releasing the receiver shell and buffer (elem_kind = 0, handles
    // never walked/freed) keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\nkept {\"n\":7}\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninetieth slice: nested array element expressions that own a fresh shell
// (direct calls/methods and fresh temporary Option/Result payload extractions)
// transfer that shell into the outer buffer instead of cloning it and leaking
// the original temporary shell/buffer reference; borrowed reads stay cloned
// ---------------------------------------------------------------------------
fn nested_array_element_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_array_element_temp_reclaim.tess")
}

fn nested_array_element_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_array_element_temp_reclaim_memory.tess")
}

const NESTED_ARRAY_ELEMENT_TEMP_RECLAIM_OUTPUT: &str =
    "calls 2 2 2\nmethod 2 20 30\nextract 2 5 8\npush 2 12 9 3\nborrow 1 9 10\nfield 2 31 40\nrepeat 2 50 51\ndone\n";

#[test]
fn bootstrap_nested_array_element_temp_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-array-element-temp-reclaim-mir");
    let source = nested_array_element_temp_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the nested array element temp reclaim fixture"
    );
}

#[test]
fn bootstrap_nested_array_element_temp_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-array-element-temp-reclaim-asm");
    let source = nested_array_element_temp_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the nested array element temp reclaim fixture"
    );
}

#[test]
fn bootstrap_nested_array_element_temp_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("nested-array-element-temp-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_nested_array_element_temp_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &nested_array_element_temp_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the nested array element temp reclaim fixture"
    );
}

#[test]
fn bootstrap_nested_array_element_temp_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-array-element-temp-reclaim-run");
    let source = nested_array_element_temp_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, NESTED_ARRAY_ELEMENT_TEMP_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        NESTED_ARRAY_ELEMENT_TEMP_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_nested_array_element_temp_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-array-element-temp-reclaim-deterministic");
    let source = nested_array_element_temp_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_nested_array_element_temp_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("nested-array-element-temp-reclaim-memory");
    let source = nested_array_element_temp_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations build nested array literals from call-result rows;
    // transferring each fresh call-result shell into the outer buffer lets the
    // binding release the outer/inner shells and buffers under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000003000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-first slice: direct Map::new()/map::new() receivers of the
// K/V-independent len() method default their unbound Map<Int, Int> type
// arguments, check without annotation and release the temporary map receiver
// after the call; bound receivers and unannotated bindings keep their rules
// ---------------------------------------------------------------------------
fn map_new_len_infer_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_new_len_infer_reclaim.tess")
}

fn map_new_len_infer_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_new_len_infer_reclaim_memory.tess")
}

const MAP_NEW_LEN_INFER_RECLAIM_OUTPUT: &str =
    "direct 0 0\nparen 0\ntyped 2 1\nafter 0 2\n";

#[test]
fn bootstrap_map_new_len_infer_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-new-len-infer-reclaim-mir");
    let source = map_new_len_infer_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the Map::new().len() inference fixture"
    );
}

#[test]
fn bootstrap_map_new_len_infer_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-new-len-infer-reclaim-asm");
    let source = map_new_len_infer_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the Map::new().len() inference fixture"
    );
}

#[test]
fn bootstrap_map_new_len_infer_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("map-new-len-infer-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_new_len_infer_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_new_len_infer_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the Map::new().len() inference fixture"
    );
}

#[test]
fn bootstrap_map_new_len_infer_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-new-len-infer-reclaim-run");
    let source = map_new_len_infer_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_NEW_LEN_INFER_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_NEW_LEN_INFER_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_map_new_len_infer_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-new-len-infer-reclaim-deterministic");
    let source = map_new_len_infer_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_new_len_infer_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map-new-len-infer-reclaim-memory");
    let source = map_new_len_infer_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations allocate fresh Map<Int, Int> temporaries and call len();
    // releasing each temporary receiver right after the call keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

#[test]
fn map_new_len_inference_keeps_unannotated_binding_e4003() {
    let dir = temp_dir("map-new-len-inference-negative");
    let source = dir.join("neg.tess");
    fs::write(
        &source,
        "import std::map;\n\nfn main() -> Unit {\n\
         \x20   let m = Map::new();\n\
         \x20   print(format(\"{}\\n\", m.len()));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write negative Map inference fixture");
    let reference = tessrc()
        .arg("check")
        .arg(&source)
        .output()
        .expect("run reference check");
    assert_eq!(
        reference.status.code(),
        Some(1),
        "unannotated `let m = Map::new()` must still report E4003"
    );
    assert!(
        String::from_utf8_lossy(&reference.stdout).contains("E4003"),
        "missing E4003 diagnostic:\n{}",
        String::from_utf8_lossy(&reference.stdout)
    );

    let bootstrap = bootstrap_compiler();
    let boot = Command::new(bootstrap)
        .arg("check")
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap check");
    assert_eq!(
        boot.status.code(),
        Some(1),
        "bootstrap unannotated `let m = Map::new()` must still report E4003"
    );
    assert!(
        String::from_utf8_lossy(&boot.stderr).contains("E4003"),
        "bootstrap missing E4003 diagnostic:\n{}",
        String::from_utf8_lossy(&boot.stderr)
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-second slice: same-module functions and methods proven to always
// return a freshly constructed object transfer ownership to the caller, so
// discarded calls release the object block and bindings release it at scope
// exit; alias/borrowed returns keep their leak-safe boundary
// ---------------------------------------------------------------------------
fn fn_object_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_object_return_reclaim.tess")
}

fn fn_object_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_object_return_reclaim_memory.tess")
}

const FN_OBJECT_RETURN_RECLAIM_OUTPUT: &str = "discard 2\nbind 3 4\nforward 14 15\nwrap 5 6\nmethod 13 14 23 24\nreceiver 3 4\noption 7\noption_discard 9\nalias 3 4\nlit 30 40\ndone\n";

#[test]
fn bootstrap_fn_object_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn-object-return-reclaim-mir");
    let source = fn_object_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the function-returned object reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_object_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn-object-return-reclaim-asm");
    let source = fn_object_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the function-returned object reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_object_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("fn-object-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_fn_object_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &fn_object_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the function-returned object reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_object_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn-object-return-reclaim-run");
    let source = fn_object_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, FN_OBJECT_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        FN_OBJECT_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_fn_object_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn-object-return-reclaim-deterministic");
    let source = fn_object_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_fn_object_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn-object-return-reclaim-memory");
    let source = fn_object_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations discard a 32-field freshly returned object; releasing the
    // returned block after each discarded call keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-third slice: `?` on a proven-fresh Option/Result operand
// transfers that fresh enum block on the error path, so functions and methods
// containing such `?` are proven fresh and callers reclaim their results;
// non-fresh operands keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn try_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_fresh_return_reclaim.tess")
}

fn try_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_fresh_return_reclaim_memory.tess")
}

const TRY_FRESH_RETURN_RECLAIM_OUTPUT: &str = "opt 5\nres 10\nfail 5\nforward 9\nmethod 21 22\nchain 31\nalias 1 1\ndone\n";

#[test]
fn bootstrap_try_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try-fresh-return-reclaim-mir");
    let source = try_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the try fresh-return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try-fresh-return-reclaim-asm");
    let source = try_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the try fresh-return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("try-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_try_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &try_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the try fresh-return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try-fresh-return-reclaim-run");
    let source = try_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, TRY_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        TRY_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_try_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try-fresh-return-reclaim-deterministic");
    let source = try_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_mir, second_mir,
        "bootstrap MIR is not deterministic"
    );
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_try_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try-fresh-return-reclaim-memory");
    let source = try_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 2.5M iterations discard four freshly returned Result enum blocks from
    // functions containing a fresh `?` operand; releasing each returned root
    // block keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3124998750000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-fourth slice: fresh temporary Option/Result constructor payload
// extractions yielding an object own the payload block in non-discarded
// contexts (bindings, reassignment, nested slots, returns) and proven-fresh
// functions/methods returning such extractions transfer ownership to callers;
// borrowed payloads and non-fresh receivers keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn payload_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_object_reclaim.tess")
}

fn payload_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_object_reclaim_memory.tess")
}

const PAYLOAD_OBJECT_RECLAIM_OUTPUT: &str = "bind 1 4\nparen 5\ntry 10 13\nfresh 12 14 25 20 21\nnested 31 33 34\nmap 51\nassign 52 53\nborrow 61 66 60\ndone\n";

#[test]
fn bootstrap_payload_object_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-object-reclaim-mir");
    let source = payload_object_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_object_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-object-reclaim-asm");
    let source = payload_object_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_object_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("payload-object-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_object_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_object_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload object reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_object_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-object-reclaim-run");
    let source = payload_object_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_OBJECT_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_OBJECT_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_payload_object_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-object-reclaim-deterministic");
    let source = payload_object_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_object_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload-object-reclaim-memory");
    let source = payload_object_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard fresh payload objects carrying a
    // 32-element array; releasing the payload blocks keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-fifth slice: omitted trait default methods returning freshly
// constructed objects are proven fresh like explicit functions/impl methods,
// so callers reclaim the returned temporary object; alias-returning default
// methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn trait_default_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_fresh_return_reclaim.tess")
}

fn trait_default_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_fresh_return_reclaim_memory.tess")
}

const TRAIT_DEFAULT_FRESH_RETURN_RECLAIM_OUTPUT: &str = "holder 3 4 3 4 8\nshape 7 8\nresult 9 10\nscaled 12 13\nborrow 80 81\ndone\n";

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-fresh-return-reclaim-mir");
    let source = trait_default_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the trait default fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-fresh-return-reclaim-asm");
    let source = trait_default_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the trait default fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("trait-default-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_trait_default_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &trait_default_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the trait default fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-fresh-return-reclaim-run");
    let source = trait_default_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, TRAIT_DEFAULT_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        TRAIT_DEFAULT_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-fresh-return-reclaim-deterministic");
    let source = trait_default_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_trait_default_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("trait-default-fresh-return-reclaim-memory");
    let source = trait_default_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard fresh trait default method results
    // carrying a 32-element array; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-sixth slice: generic free functions and method-level generic
// methods returning freshly constructed objects are proven fresh and callers
// reclaim the returned temporary object; alias-returning generic functions
// and methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fresh_return_reclaim.tess")
}

fn generic_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fresh_return_reclaim_memory.tess")
}

const GENERIC_FRESH_RETURN_RECLAIM_OUTPUT: &str = "discard 2\nbind 3 4\nforward 14 15\nmethod 13 14 24 25\nboxed 8 9\nreceiver 3 4\noption 7\noption_discard 9\nalias 3 4\npassthrough 2 3\ndone\n";

#[test]
fn bootstrap_generic_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-fresh-return-reclaim-mir");
    let source = generic_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-fresh-return-reclaim-asm");
    let source = generic_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("generic-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-fresh-return-reclaim-run");
    let source = generic_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-fresh-return-reclaim-deterministic");
    let source = generic_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-fresh-return-reclaim-memory");
    let source = generic_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard fresh generic function and generic
    // method results carrying a 32-element array; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-seventh slice: impl-level generic block methods returning
// freshly constructed objects are proven fresh and callers reclaim the
// returned temporary object; alias-returning methods and concrete impl
// overrides keep the leak-safe/precedence boundary
// ---------------------------------------------------------------------------
fn generic_impl_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_fresh_return_reclaim.tess")
}

fn generic_impl_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_fresh_return_reclaim_memory.tess")
}

const GENERIC_IMPL_FRESH_RETURN_RECLAIM_OUTPUT: &str = "box 3 1 4 1 3 7 3 9\npair 9 k k\nshape 1\nopt 1\nconcrete 4 11 3\nalias 3 1\nbool true 1\ndone\n";

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-mir");
    let source = generic_impl_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic impl fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-asm");
    let source = generic_impl_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic impl fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("generic-impl-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_impl_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_impl_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic impl fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-run");
    let source = generic_impl_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_IMPL_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_IMPL_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-deterministic");
    let source = generic_impl_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-memory");
    let source = generic_impl_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard fresh impl-level generic static and
    // instance method results carrying a 32-element array; releasing the
    // object blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-eighth/ninety-ninth slices: returning a local fresh binding and
// returning a proven fresh method call on a known non-self receiver join the
// fresh-return fixed point; reassigned/shadowed locals and unproven/unknown
// receivers keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn local_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("local_fresh_return_reclaim.tess")
}

fn local_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("local_fresh_return_reclaim_memory.tess")
}

const LOCAL_FRESH_RETURN_RECLAIM_OUTPUT: &str = "local 1 2 3 15\nreceiver 16 18 20 13\nsafe 30 30 30 33\nunproven 40 40 40 41\ngeneric 50 52 51\nbump 61 71 61\ndone\n";

#[test]
fn bootstrap_local_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("local-fresh-return-reclaim-mir");
    let source = local_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the local fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_local_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("local-fresh-return-reclaim-asm");
    let source = local_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the local fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_local_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("local-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_local_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &local_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the local fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_local_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("local-fresh-return-reclaim-run");
    let source = local_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, LOCAL_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        LOCAL_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_local_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("local-fresh-return-reclaim-deterministic");
    let source = local_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_local_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("local-fresh-return-reclaim-memory");
    let source = local_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through a local binding or typed receiver; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundredth slice: returning a proven fresh method call on a field
// projection receiver (`self.field`, `local.field`, chained fields) joins the
// fresh-return fixed point; unknown fields, unproven methods and alias returns
// keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn field_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("field_receiver_fresh_return_reclaim.tess")
}

fn field_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("field_receiver_fresh_return_reclaim_memory.tess")
}

const FIELD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "self 30 31 30 32\nfield 33 34 30 35\nchain 40 41 42 43\ngeneric 50 51 50 52\nsafe 60 1 61 3\ndone\n";

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-mir");
    let source = field_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the field receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-asm");
    let source = field_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the field receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("field-receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_field_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &field_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the field receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-run");
    let source = field_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, FIELD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        FIELD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-deterministic");
    let source = field_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-memory");
    let source = field_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through field-projection receivers; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-first slice: returning a proven fresh method call on a index_receiver receiver joins the
// fresh-return fixed point; alias returns and unproven methods keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn index_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("index_receiver_fresh_return_reclaim.tess")
}

fn index_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("index_receiver_fresh_return_reclaim_memory.tess")
}

const INDEX_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "index 10 31 10 32\nvalues 31 33 8 34 35 36\nsafe 10 1 20 2\ndone\n";

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-mir");
    let source = index_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the index_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-asm");
    let source = index_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the index_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("index_receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_index_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &index_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the index_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-run");
    let source = index_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, INDEX_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        INDEX_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-deterministic");
    let source = index_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-memory");
    let source = index_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through index_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-second slice: returning a proven fresh method call on a call_return_receiver receiver joins the
// fresh-return fixed point; alias returns and unproven methods keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn call_return_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_return_receiver_fresh_return_reclaim.tess")
}

fn call_return_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_return_receiver_fresh_return_reclaim_memory.tess")
}

const CALL_RETURN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "call 40 31 30 32\nchain 20 33 41 34 6 35\nsafe 20 1 20 1\ndone\n";

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-mir");
    let source = call_return_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the call_return_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-asm");
    let source = call_return_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the call_return_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_call_return_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &call_return_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the call_return_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-run");
    let source = call_return_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CALL_RETURN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CALL_RETURN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-deterministic");
    let source = call_return_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-memory");
    let source = call_return_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through call_return_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-third/fourth slices: returning a proven fresh method call
// on a payload_receiver receiver (fresh temporary Option/Result constructor
// payload extraction or known Option/Result receiver type via
// unwrap/unwrap_err) joins the fresh-return fixed point; alias returns and
// unproven methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn payload_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_receiver_fresh_return_reclaim.tess")
}

fn payload_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_receiver_fresh_return_reclaim_memory.tess")
}

const PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 2 4 6 8 10 12 14\nknown 16 18 20 23 25 27 29 31 33 35\nsafe 24 19 1 21 10 0\ndone\n";

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-mir");
    let source = payload_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the payload_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-asm");
    let source = payload_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the payload_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_payload_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &payload_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the payload_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-run");
    let source = payload_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-deterministic");
    let source = payload_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("payload_receiver-fresh-return-reclaim-memory");
    let source = payload_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through payload_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}
// M23C hundred-and-fifth/sixth slices: returning a proven fresh method call
// on a for-loop variable receiver or a match pattern-binding receiver joins
// the fresh-return fixed point; unknown/conflicting binding types, unproven
// methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn loop_match_binding_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("loop_match_binding_receiver_fresh_return_reclaim.tess")
}

fn loop_match_binding_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("loop_match_binding_receiver_fresh_return_reclaim_memory.tess")
}

const LOOP_MATCH_BINDING_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 6 7 8 9 10\nsafe 1 12 25 0 1 2\ndone\n";

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-mir");
    let source = loop_match_binding_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the loop_match_binding_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-asm");
    let source = loop_match_binding_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the loop_match_binding_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_loop_match_binding_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &loop_match_binding_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the loop_match_binding_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-run");
    let source = loop_match_binding_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, LOOP_MATCH_BINDING_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        LOOP_MATCH_BINDING_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-deterministic");
    let source = loop_match_binding_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("loop_match_binding_receiver-fresh-return-reclaim-memory");
    let source = loop_match_binding_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through loop_match_binding_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}


// M23C hundred-and-seventh/eighth slices: proven fresh method calls whose
// receiver is a payload extraction from an Option sugar annotation (`T?`
// normalized to `Option<T>`) or a pattern binding of a declared non-generic
// enum variant constructor call join the fresh-return fixed point;
// unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_sugar_enum_ctor_receiver_fresh_return_reclaim.tess")
}

fn option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join(
            "option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory.tess",
        )
}

const OPTION_SUGAR_ENUM_CTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 21 0 1 12 1 14 1 15\ndone\n";

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-mir");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the option_sugar_enum_ctor_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-asm");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the option_sugar_enum_ctor_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_option_sugar_enum_ctor_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the option_sugar_enum_ctor_receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-run");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, OPTION_SUGAR_ENUM_CTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        OPTION_SUGAR_ENUM_CTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-deterministic");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_sugar_enum_ctor_receiver-fresh-return-reclaim-memory");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through option_sugar_enum_ctor_receiver receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}


// M23C hundred-and-ninth slice: proven fresh method calls whose receiver is a
// `?` payload extraction from a fresh `some(...)`/`ok(...)` constructor, a
// proven fresh function call or a nested `?` join the fresh-return fixed
// point; non-fresh `?` operands, unproven methods and alias returns keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn try_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_operator_receiver_fresh_return_reclaim.tess")
}

fn try_operator_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join(
            "try_operator_receiver_fresh_return_reclaim_memory.tess",
        )
}

const TRY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 9 4\ndone\n";

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = try_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the try_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = try_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the try_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_try_operator_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &try_operator_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the try_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = try_operator_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, TRY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        TRY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = try_operator_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("try_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = try_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through try_operator_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000000\n"
    );
}


// M23C hundred-and-tenth slice: proven fresh method calls whose receiver is a
// unary reference expression (`&param`, `&local`, `&field`, `&self.field` and
// chained field borrows) join the fresh-return fixed point; unproven methods
// and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn reference_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("reference_receiver_fresh_return_reclaim.tess")
}

fn reference_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join(
            "reference_receiver_fresh_return_reclaim_memory.tess",
        )
}

const REFERENCE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5\nsafe 8 11\ndone\n";

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = reference_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the reference_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = reference_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the reference_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_reference_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &reference_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the reference_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = reference_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, REFERENCE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        REFERENCE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = reference_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("reference_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = reference_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through reference_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}

// M23C hundred-and-eleventh slice: proven fresh method calls whose receiver is a declared non-generic enum unit variant path (`Wrap::Empty`, directly, through a `let`-inferred local or an array of unit variants) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn unit_variant_path_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unit_variant_path_receiver_fresh_return_reclaim.tess")
}

fn unit_variant_path_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join(
            "unit_variant_path_receiver_fresh_return_reclaim_memory.tess",
        )
}

const UNIT_VARIANT_PATH_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4\nsafe 6 4 7 5\ndone\n";

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = unit_variant_path_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = unit_variant_path_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_unit_variant_path_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &unit_variant_path_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = unit_variant_path_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, UNIT_VARIANT_PATH_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        UNIT_VARIANT_PATH_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = unit_variant_path_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = unit_variant_path_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through unit_variant_path_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-twelfth slice: proven fresh method calls whose receiver is a `-> Self` call result, a `Self`-typed parameter or a `Self`-annotated local joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn self_type_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("self_type_receiver_fresh_return_reclaim.tess")
}

fn self_type_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join(
            "self_type_receiver_fresh_return_reclaim_memory.tess",
        )
}

const SELF_TYPE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5\nsafe 6 0\ndone\n";

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = self_type_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the self_type_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = self_type_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the self_type_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_self_type_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &self_type_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the self_type_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = self_type_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, SELF_TYPE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        SELF_TYPE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = self_type_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = self_type_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through self_type_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}

// M23C hundred-and-thirteenth slice: proven fresh method calls whose receiver resolves through generic argument substitution (`Box<Inner>` field/method `-> T` and generic enum `Opt<Inner>` match payload binding) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_receiver_fresh_return_reclaim.tess")
}

fn generic_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_receiver_fresh_return_reclaim_memory.tess")
}

const GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 7\nsafe 7 0\ndone\n";

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = generic_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = generic_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-fourteenth slice: proven fresh method calls whose receiver resolves through top-level type aliases (`Held` -> `Inner`, alias chains, alias to array/generic box/Result payload) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn alias_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("alias_receiver_fresh_return_reclaim.tess")
}

fn alias_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("alias_receiver_fresh_return_reclaim_memory.tess")
}

const ALIAS_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 9 10 9\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = alias_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the alias_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = alias_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the alias_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_alias_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &alias_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the alias_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = alias_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ALIAS_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ALIAS_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = alias_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = alias_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through alias_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-fifteenth slice: proven fresh method calls whose receiver resolves
// through built-in array method results (`get`/`pop` -> `Option<T>`, `slice` -> `[T]`,
// including `std::vec` module-qualified forms) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn array_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_method_receiver_fresh_return_reclaim.tess")
}

fn array_method_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_method_receiver_fresh_return_reclaim_memory.tess")
}

const ARRAY_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 9\nsafe 9 9\ndone\n";

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = array_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array method receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = array_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array method receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_method_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_method_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array method receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = array_method_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = array_method_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = array_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    //     // through array_method_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// M23C hundred-and-sixteenth slice: proven fresh method calls whose receiver resolves
// through a declared generic enum variant constructor call (`Opt::Full(x)` -> `Opt<Inner>`,
// including direct `match` scrutinees, `let`-inferred locals and array elements) joins the
// fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_enum_constructor_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_constructor_receiver_fresh_return_reclaim.tess")
}

fn generic_enum_constructor_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_constructor_receiver_fresh_return_reclaim_memory.tess")
}

const GENERIC_ENUM_CONSTRUCTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic enum constructor receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic enum constructor receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_enum_constructor_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_enum_constructor_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic enum constructor receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_ENUM_CONSTRUCTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_ENUM_CONSTRUCTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_constructor_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    //     // through generic_enum_constructor_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-seventeenth slice: proven fresh method calls whose receiver resolves
// through method-level generic arguments inferred from call argument receiver types
// (`x.boxed(y)` / `Inner::make_box(y)` -> `Box<Inner>`) joins the fresh-return fixed point;
// unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn method_generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_generic_receiver_fresh_return_reclaim.tess")
}

fn method_generic_receiver_fresh_return_reclaim_memory_fixture()
    -> PathBuf
{
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_generic_receiver_fresh_return_reclaim_memory.tess")
}

const METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 3 4 7\ndone\n";

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_mir_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = method_generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the method generic receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_asm_matches_reference(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = method_generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the method generic receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_win64_asm_matches_reference(
) {
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_method_generic_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &method_generic_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the method generic receiver fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = method_generic_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_emit_is_deterministic(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = method_generic_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_releases_under_memory_cap(
) {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = method_generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    //     // through method_generic_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}



// M23C hundred-and-eighteenth slice: proven fresh method calls whose receiver resolves through generic free function return types inferred from argument receiver types (`wrap(x)` -> `Box<Inner>`, `pair_of(a, b)` -> `Pair<Inner, Inner>`) join the fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_fn_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fn_receiver_fresh_return_reclaim.tess")
}

fn generic_fn_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fn_receiver_fresh_return_reclaim_memory.tess")
}

const GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 6 7 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = generic_fn_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = generic_fn_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_fn_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_fn_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = generic_fn_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = generic_fn_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_fn_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_fn_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}



// M23C hundred-and-nineteenth slice: proven fresh method calls whose receiver resolves through generic struct literal instantiation inferred from field initializer receiver types (`Box { value: x }` -> `Box<Inner>`, skipping concrete fields) join the fresh-return fixed point; compound generic parameters, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_struct_literal_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_literal_receiver_fresh_return_reclaim.tess")
}

fn generic_struct_literal_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_literal_receiver_fresh_return_reclaim_memory.tess")
}

const GENERIC_STRUCT_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_struct_literal_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_struct_literal_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_STRUCT_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_STRUCT_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_struct_literal_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}



// M23C hundred-and-twentieth slice: proven fresh method calls whose receiver resolves through static method calls on impl-level generic blocks (`impl<T> Box<T>` `Box::wrap(x)` -> `Box<Inner>`, including `-> Self` returns and multiple impl parameters) join the fresh-return fixed point; instance methods, unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn impl_generic_static_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_static_receiver_fresh_return_reclaim.tess")
}

fn impl_generic_static_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_static_receiver_fresh_return_reclaim_memory.tess")
}

const IMPL_GENERIC_STATIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 6 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = impl_generic_static_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = impl_generic_static_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_impl_generic_static_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &impl_generic_static_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = impl_generic_static_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, IMPL_GENERIC_STATIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        IMPL_GENERIC_STATIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = impl_generic_static_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = impl_generic_static_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through impl_generic_static_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-first slice: composite generic parameter patterns (`Box<T>`, `Option<T>`) for generic free functions and method-level generic methods infer their type arguments from argument receiver types (`wrap_boxed(Box { value: x })` -> `Holder<Inner>`) and join the fresh-return fixed point; unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn compound_generic_fn_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_fn_receiver_fresh_return_reclaim.tess")
}

fn compound_generic_fn_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_fn_receiver_fresh_return_reclaim_memory.tess")
}

const COMPOUND_GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_compound_generic_fn_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &compound_generic_fn_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, COMPOUND_GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        COMPOUND_GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through compound_generic_fn_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-second slice: composite generic parameter patterns for impl-level generic static methods (`Box<T>`) and generic struct literal fields (`Wrapped<T>` field `Box<T>`) infer their instantiation from argument receiver types and join the fresh-return fixed point; mismatched shapes, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn compound_generic_context_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_context_receiver_fresh_return_reclaim.tess")
}

fn compound_generic_context_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_context_receiver_fresh_return_reclaim_memory.tess")
}

const COMPOUND_GENERIC_CONTEXT_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 6 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = compound_generic_context_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = compound_generic_context_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_compound_generic_context_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &compound_generic_context_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = compound_generic_context_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, COMPOUND_GENERIC_CONTEXT_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        COMPOUND_GENERIC_CONTEXT_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = compound_generic_context_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = compound_generic_context_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through compound_generic_context_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-third slice: method-level generic methods declared in impl-level generic blocks infer their method generic arguments from argument receiver types and substitute impl generic arguments from the receiver (`b.boxed(y)` -> `Box<Inner>`, `b.paired(y)` / `Box::make_pair(b, y)` -> `Holder<Inner, Inner>`) and join the fresh-return fixed point; unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn impl_generic_method_generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_method_generic_receiver_fresh_return_reclaim.tess")
}

fn impl_generic_method_generic_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_method_generic_receiver_fresh_return_reclaim_memory.tess")
}

const IMPL_GENERIC_METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_impl_generic_method_generic_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &impl_generic_method_generic_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, IMPL_GENERIC_METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        IMPL_GENERIC_METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through impl_generic_method_generic_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-fourth slice: declared generic enum variant constructors with composite generic payload patterns (`Box<T>`, `Option<T>`, `[T]`) infer their instantiation from argument receiver types (`Wrapped::Full(Box { value: x })` -> `Wrapped<Inner>`) and join the fresh-return fixed point; unknown argument types, conflicting/mismatched patterns, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_composite_payload_receiver_fresh_return_reclaim.tess")
}

fn generic_enum_composite_payload_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_composite_payload_receiver_fresh_return_reclaim_memory.tess")
}

const GENERIC_ENUM_COMPOSITE_PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 10 4 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_generic_enum_composite_payload_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, GENERIC_ENUM_COMPOSITE_PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        GENERIC_ENUM_COMPOSITE_PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_enum_composite_payload_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-fifth slice: calls through function-pointer parameters, local lambdas and returned function pointers resolve their declared return receiver type (`fn()->Ret`) so proven fresh method calls on their results join the fresh-return fixed point; unknown return types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn fn_pointer_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_pointer_receiver_fresh_return_reclaim.tess")
}

fn fn_pointer_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_pointer_receiver_fresh_return_reclaim_memory.tess")
}

const FN_POINTER_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 2 2 6 8 5 6 7 1\nloop 33\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = fn_pointer_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the fn_pointer_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = fn_pointer_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the fn_pointer_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_fn_pointer_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &fn_pointer_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the fn_pointer_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = fn_pointer_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, FN_POINTER_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        FN_POINTER_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = fn_pointer_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = fn_pointer_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through fn_pointer_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-sixth slice: Map transfer, return and aggregate-storage escape and alias boundaries stay leak-safe (`prefer leaking over dangling`); function/method returned Maps, struct/[Map]/Option<Map> aggregate storage, field aliases/replacements and borrowed-parameter alias returns keep both ends valid and reclaimable paths hold 1M iterations under 128 MiB
// ---------------------------------------------------------------------------
fn map_transfer_alias_boundary_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_transfer_alias_boundary.tess")
}

fn map_transfer_alias_boundary_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_transfer_alias_boundary_memory.tess")
}

const MAP_TRANSFER_ALIAS_BOUNDARY_OUTPUT: &str = "return 20 1 60 80 90 8\nagg 14 100 1 1 1\nreplace 200 210\nkeep 300 300\ndone\n";

#[test]
fn bootstrap_map_transfer_alias_boundary_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-mir");
    let source = map_transfer_alias_boundary_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map_transfer_alias_boundary fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_transfer_alias_boundary_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-asm");
    let source = map_transfer_alias_boundary_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map_transfer_alias_boundary fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_transfer_alias_boundary_win64_asm_matches_reference() {
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_transfer_alias_boundary_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_transfer_alias_boundary_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map_transfer_alias_boundary fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_transfer_alias_boundary_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-run");
    let source = map_transfer_alias_boundary_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_TRANSFER_ALIAS_BOUNDARY_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_TRANSFER_ALIAS_BOUNDARY_OUTPUT
    );
}

#[test]
fn bootstrap_map_transfer_alias_boundary_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-deterministic");
    let source = map_transfer_alias_boundary_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_transfer_alias_boundary_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-memory");
    let source = map_transfer_alias_boundary_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // each iteration uses reclaimable Map transfer/return/aggregate-storage paths
    // through map_transfer_alias_boundary receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}

// M23C hundred-and-twenty-seventh slice: composite type arguments (`T?` Option sugar, `[T]` arrays and `fn(...) -> T` pointers) inside generic instantiations canonicalize their receiver type spelling (`Box<Inner?>` -> `Box<Option<Inner>>`, `Box<[Inner]>` -> `Box<[Inner]>`) so generic field/method substitution resolves nested receivers and proven fresh method calls join the fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn composite_generic_arg_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("composite_generic_arg_receiver_fresh_return_reclaim.tess")
}

fn composite_generic_arg_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("composite_generic_arg_receiver_fresh_return_reclaim_memory.tess")
}

const COMPOSITE_GENERIC_ARG_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 2 3 4 5 6 7 8 7\nsafe 3 4\ndone\n";

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_composite_generic_arg_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &composite_generic_arg_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, COMPOSITE_GENERIC_ARG_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        COMPOSITE_GENERIC_ARG_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind two Payload objects carrying 32-element arrays
// through composite_generic_arg_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-twenty-eighth slice: built-in `String` method return types (`len`/predicates/`split`/`chars`/transforms/`parse_int`) feed generic argument inference so proven fresh method calls on `Box::wrap(s.method())` receivers join the fresh-return fixed point; non-string receivers, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn string_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_method_receiver_fresh_return_reclaim.tess")
}

fn string_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_method_receiver_fresh_return_reclaim_memory.tess")
}

const STRING_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 5 1 1 1 3 5 2 2 2 3 42\nunknown 1\ndone\n";

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = string_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the string_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = string_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the string_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_string_method_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &string_method_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the string_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = string_method_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STRING_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        STRING_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = string_method_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = string_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
// through string_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-twenty-ninth slice: built-in array and `std::vec` scalar/boolean return methods (`len`/`is_empty`/`contains`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; non-array receivers, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn array_scalar_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_scalar_method_receiver_fresh_return_reclaim.tess")
}

fn array_scalar_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_scalar_method_receiver_fresh_return_reclaim_memory.tess")
}

const ARRAY_SCALAR_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 3 0 1 3 0\nempty 1\nunknown 1\ndone\n";

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = array_scalar_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = array_scalar_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_array_scalar_method_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &array_scalar_method_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = array_scalar_method_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, ARRAY_SCALAR_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        ARRAY_SCALAR_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = array_scalar_method_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = array_scalar_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
// through array_scalar_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirtieth slice: built-in `Option`/`Result` boolean predicate methods (`is_some`/`is_none`/`is_ok`/`is_err` -> `Bool`) and primitive scalar `to_string()` methods (`Int`/`Bool`/`Char` -> `String`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn option_result_primitive_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_primitive_method_receiver_fresh_return_reclaim.tess")
}

fn option_result_primitive_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_primitive_method_receiver_fresh_return_reclaim_memory.tess")
}

const OPTION_RESULT_PRIMITIVE_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 1 1 1 42 true A\nsafe 1\ndone\n";

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_option_result_primitive_method_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &option_result_primitive_method_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, OPTION_RESULT_PRIMITIVE_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        OPTION_RESULT_PRIMITIVE_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through option_result_primitive_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-first slice: built-in `Map<K, V>` method return types (`get` -> `Option<V>`, `keys` -> `[K]`, `len` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(m.method(...))` receivers join the fresh-return fixed point; non-map receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn map_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_method_receiver_fresh_return_reclaim.tess")
}

fn map_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_method_receiver_fresh_return_reclaim_memory.tess")
}

const MAP_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 2 2 2 1 3\nsafe 2\ndone\n";

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = map_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = map_method_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_method_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_method_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = map_method_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = map_method_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = map_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through map_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-second slice: module-qualified `std::string` calls (`byte_slice` -> `String`, `byte_find`/`byte_at` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(string::...(...))` receivers join the fresh-return fixed point; unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn std_string_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_string_call_receiver_fresh_return_reclaim.tess")
}

fn std_string_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_string_call_receiver_fresh_return_reclaim_memory.tess")
}

const STD_STRING_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 3 2 97\nsafe 97\ndone\n";

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = std_string_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the std_string_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = std_string_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the std_string_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_std_string_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &std_string_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the std_string_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = std_string_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, STD_STRING_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        STD_STRING_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = std_string_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = std_string_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through std_string_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-third slice: unary operator receivers (`!` -> `Bool`; `-`/`+`/`~` keep their operand's receiver type) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn unary_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unary_operator_receiver_fresh_return_reclaim.tess")
}

fn unary_operator_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unary_operator_receiver_fresh_return_reclaim_memory.tess")
}

const UNARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 0 -5 7 -1 -9\nsafe 0\ndone\n";

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = unary_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the unary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = unary_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the unary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_unary_operator_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &unary_operator_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the unary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = unary_operator_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, UNARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        UNARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = unary_operator_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = unary_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through unary_operator_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-fourth slice: binary operator receivers (comparisons and logical operators -> `Bool`; arithmetic, bitwise and string concatenation keep the left operand's receiver type, falling back to the right operand) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn binary_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binary_operator_receiver_fresh_return_reclaim.tess")
}

fn binary_operator_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binary_operator_receiver_fresh_return_reclaim_memory.tess")
}

const BINARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 1 0 1 5 6 6 abcd 4\nsafe 1\ndone\n";

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = binary_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the binary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = binary_operator_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the binary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_binary_operator_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &binary_operator_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the binary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = binary_operator_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, BINARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        BINARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = binary_operator_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = binary_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through binary_operator_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-fifth slice: cast receivers (`x as T` -> `T`) and literal receivers (`"s"` -> `String`, `'c'` -> `Char`, `true`/`false` -> `Bool`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn cast_literal_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("cast_literal_receiver_fresh_return_reclaim.tess")
}

fn cast_literal_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("cast_literal_receiver_fresh_return_reclaim_memory.tess")
}

const CAST_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 9 9 6 abc true a\nsafe 1\ndone\n";

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = cast_literal_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the cast_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = cast_literal_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the cast_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_cast_literal_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &cast_literal_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the cast_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = cast_literal_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, CAST_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        CAST_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = cast_literal_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = cast_literal_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through cast_literal_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-sixth slice: module-qualified `std::map` call receivers (`map::get` -> `Option<V>`, `map::keys` -> `[K]`, `map::len` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(map::...)` receivers join the fresh-return fixed point; non-map receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn map_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_call_receiver_fresh_return_reclaim.tess")
}

fn map_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_call_receiver_fresh_return_reclaim_memory.tess")
}

const MAP_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 2 2 2 1 3\nsafe 2\ndone\n";

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = map_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = map_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = map_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = map_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = map_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through map_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-seventh slice: module-qualified `std::path` calls (`join`/`basename`/`dirname` -> `String`, `extension` -> `Option<String>`) and `std::cli` calls (`args` -> `[String]`, `env` -> `Option<String>`) feed generic argument inference so proven fresh method calls on `Box::wrap(path::.../cli::...)` receivers join the fresh-return fixed point; non-string/unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn path_cli_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("path_cli_call_receiver_fresh_return_reclaim.tess")
}

fn path_cli_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("path_cli_call_receiver_fresh_return_reclaim_memory.tess")
}

const PATH_CLI_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 10 c.tess a 3 0 0 0\nsafe 4\ndone\n";

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = path_cli_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the path_cli_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = path_cli_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the path_cli_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_path_cli_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &path_cli_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the path_cli_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = path_cli_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PATH_CLI_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PATH_CLI_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = path_cli_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = path_cli_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through path_cli_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-thirty-eighth slice: module-qualified `std::fs` calls (`exists`/`is_dir` -> `Bool`, `read_text`/`list_dir`/`write_text`/`write_bytes`/`copy`/`remove` -> `Result<...,Error>`) and `std::io` calls (`read_line`/`stdin`/`stdout`/`stderr`/`write`/`flush` -> `Result<...,Error>`) feed generic argument inference so proven fresh method calls on `Box::wrap(fs::.../io::...)` receivers join the fresh-return fixed point; non-string/unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn fs_io_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fs_io_call_receiver_fresh_return_reclaim.tess")
}

fn fs_io_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fs_io_call_receiver_fresh_return_reclaim_memory.tess")
}

const FS_IO_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 0 1 1 1 0\nsafe 0\ndone\n";

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = fs_io_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the fs_io_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = fs_io_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the fs_io_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_fs_io_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &fs_io_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the fs_io_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = fs_io_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, FS_IO_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        FS_IO_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = fs_io_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = fs_io_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through fs_io_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-139th slice: module-qualified `std::process` calls (Int receivers resolve `process::poll/write/read(...)` and string receivers resolve `run/spawn/stdout_write`) feed generic argument inference so proven fresh method calls on `Box::wrap(process::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn process_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("process_call_receiver_fresh_return_reclaim.tess")
}

fn process_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("process_call_receiver_fresh_return_reclaim_memory.tess")
}

const PROCESS_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 0 0 0 1 0\nsafe 0\ndone\n";

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = process_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the process_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = process_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the process_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_process_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &process_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the process_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = process_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, PROCESS_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        PROCESS_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = process_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = process_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through process_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-140th slice: module-qualified `std::json` calls (string receivers resolve `json::parse(...)` and `Json` receivers resolve `json::stringify(...)`) feed generic argument inference so proven fresh method calls on `Box::wrap(json::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn json_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("json_call_receiver_fresh_return_reclaim.tess")
}

fn json_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("json_call_receiver_fresh_return_reclaim_memory.tess")
}

const JSON_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 1 7 7 5 1\nsafe 1\ndone\n";

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = json_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the json_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = json_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the json_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_json_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &json_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the json_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = json_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, JSON_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        JSON_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = json_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = json_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through json_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-141st slice: module-qualified `std::dynlib` calls (string receivers resolve `dynlib::open(...)` and `Module` receivers resolve `close/abi_version/info/has_symbol/last_error`) feed generic argument inference so proven fresh method calls on `Box::wrap(dynlib::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn dynlib_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("dynlib_call_receiver_fresh_return_reclaim.tess")
}

fn dynlib_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("dynlib_call_receiver_fresh_return_reclaim_memory.tess")
}

const DYNLIB_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str = "fresh 1 1\nsafe 1\ndone\n";

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-mir");
    let source = dynlib_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the dynlib_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-asm");
    let source = dynlib_call_receiver_fresh_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the dynlib_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_win64_asm_matches_reference() {
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_dynlib_call_receiver_fresh_return_reclaim_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &dynlib_call_receiver_fresh_return_reclaim_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the dynlib_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-run");
    let source = dynlib_call_receiver_fresh_return_reclaim_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, DYNLIB_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DYNLIB_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT
    );
}

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-deterministic");
    let source = dynlib_call_receiver_fresh_return_reclaim_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = dynlib_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    // 1M iterations bind and discard results carrying a 32-element array
    // through dynlib_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-forty-second slice: extended Map transfer/return/aggregate-storage escape and alias boundary fixtures stay leak-safe ("prefer leaking over dangling") on both ends
// ---------------------------------------------------------------------------
fn map_escape_alias_boundary_extended_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_escape_alias_boundary_extended.tess")
}

const MAP_ESCAPE_ALIAS_BOUNDARY_EXTENDED_OUTPUT: &str = "forward 2 2 3 6 3\nalias 7 10 9\ncarry 42 11 15 13\ndone\n";

#[test]
fn bootstrap_map_escape_alias_boundary_extended_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim-mir");
    let source = map_escape_alias_boundary_extended_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the map_escape_alias_boundary_extended fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_escape_alias_boundary_extended_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim-asm");
    let source = map_escape_alias_boundary_extended_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the map_escape_alias_boundary_extended fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_escape_alias_boundary_extended_win64_asm_matches_reference() {
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim-win64-asm");
    let driver = dir.join("selfcheck");
    build_driver(
        "m23c_selfcheck_map_escape_alias_boundary_extended_win64.tess",
        &driver,
    );
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(
        &map_escape_alias_boundary_extended_fixture(),
        "x86_64-pc-windows-msvc",
    );
    assert_eq!(
        actual, expected,
        "bootstrap Win64 assembly differs for the map_escape_alias_boundary_extended fresh return reclaim fixture"
    );
}

#[test]
fn bootstrap_map_escape_alias_boundary_extended_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim-run");
    let source = map_escape_alias_boundary_extended_fixture();
    let output = build_and_run_bootstrap(compiler, &source, &dir.join("app"));
    assert_eq!(output, MAP_ESCAPE_ALIAS_BOUNDARY_EXTENDED_OUTPUT);

    let reference_app = dir.join("reference-app");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&reference_app)
        .arg(&source)
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("reference build");
    assert!(
        build.status.success(),
        "reference build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&reference_app)
        .output()
        .expect("run reference app");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        MAP_ESCAPE_ALIAS_BOUNDARY_EXTENDED_OUTPUT
    );
}

#[test]
fn bootstrap_map_escape_alias_boundary_extended_emit_is_deterministic() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim-deterministic");
    let source = map_escape_alias_boundary_extended_fixture();
    let first_mir = emit_mir_with(compiler, &source, &dir, "first");
    let second_mir = emit_mir_with(compiler, &source, &dir, "second");
    assert_eq!(first_mir, second_mir, "bootstrap MIR is not deterministic");
    let first_asm = emit_asm_with(compiler, &source, &dir, "first-asm");
    let second_asm = emit_asm_with(compiler, &source, &dir, "second-asm");
    assert_eq!(
        first_asm, second_asm,
        "bootstrap assembly is not deterministic"
    );
}

fn string_reclaim_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_reclaim.tess")
}

fn string_reclaim_memory_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_reclaim_memory.tess")
}

fn string_fn_return_reclaim_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_fn_return_reclaim.tess")
}

fn string_fn_return_reclaim_memory_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_fn_return_reclaim_memory.tess")
}

const STRING_RECLAIM_OUTPUT: &str = "v=012 eq=true\n";

#[test]
fn bootstrap_string_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-reclaim-mir");
    let source = string_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the string reclamation fixture"
    );
}

#[test]
fn bootstrap_string_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-reclaim-asm");
    let source = string_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the string reclamation fixture"
    );
}

#[test]
fn bootstrap_string_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-reclaim-run");
    let source = string_reclaim_fixture();
    let app = dir.join("app");
    let stdout = build_and_run_bootstrap(compiler, &source, &app);
    assert_eq!(stdout, STRING_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_string_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-reclaim-memory");
    let source = string_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    // Without String reclamation the 20,000 rounds retain about 240 MiB
    // (> 128 MiB cap); releasing `out` intermediates keeps the run bounded.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "2208890\n");
}

const STRING_FN_RETURN_RECLAIM_OUTPUT: &str =
    "012345678|ababab|012345678|abab|abab|xy|xy\n";

#[test]
fn bootstrap_string_fn_return_reclaim_mir_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-fn-return-reclaim-mir");
    let source = string_fn_return_reclaim_fixture();
    let actual = emit_mir_with(compiler, &source, &dir, "boot");
    let expected = emit_mir_with(Path::new(env!("CARGO_BIN_EXE_tessrc")), &source, &dir, "ref");
    assert_eq!(
        actual, expected,
        "bootstrap MIR differs for the String return reclamation fixture"
    );
    assert!(
        actual.contains("tess_str_retain"),
        "String return normalization must emit tess_str_retain for borrowed returns"
    );
}

#[test]
fn bootstrap_string_fn_return_reclaim_asm_matches_reference() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-fn-return-reclaim-asm");
    let source = string_fn_return_reclaim_fixture();
    let actual = emit_asm_with(compiler, &source, &dir, "boot");
    let expected = reference_asm(&source);
    assert_eq!(
        actual, expected,
        "bootstrap assembly differs for the String return reclamation fixture"
    );
}

#[test]
fn bootstrap_string_fn_return_reclaim_runs() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-fn-return-reclaim-run");
    let source = string_fn_return_reclaim_fixture();
    let app = dir.join("app");
    let stdout = build_and_run_bootstrap(compiler, &source, &app);
    assert_eq!(stdout, STRING_FN_RETURN_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_string_fn_return_reclaim_releases_under_memory_cap() {
    let compiler = bootstrap_compiler();
    let dir = temp_dir("string-fn-return-reclaim-memory");
    let source = string_fn_return_reclaim_memory_fixture();
    let app = dir.join("app");
    let build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&app)
        .arg(&source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "202000000\n");
}
