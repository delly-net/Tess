//! Integration tests for the bootstrap compiler's M4 toolchain parity:
//! `tess test/fmt/doc/dap`, directory recursion, `--json-errors` and
//! `--debug` DWARF line tables. Tests needing `clang` or `lldb-dap` are
//! skipped (not failed) when the tools are unavailable.

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn clang_available() -> bool {
    tessc::codegen::find_clang().is_some()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m8-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn bootstrap_sources() -> String {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("compiler-tess")
        .join("src");
    let mut files: Vec<PathBuf> = fs::read_dir(&src_dir)
        .expect("read compiler-tess/src")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "tess"))
        .collect();
    files.sort();
    let mut combined = String::new();
    for file in files {
        combined.push_str(&fs::read_to_string(&file).expect("read bootstrap source"));
        combined.push('\n');
    }
    combined
}

fn build_bootstrap() -> Option<PathBuf> {
    if !clang_available() {
        eprintln!("skipping bootstrap toolchain test: clang not found");
        return None;
    }
    let dir = temp_dir("bootstrap");
    let combined_path = dir.join("tessc_tess.tess");
    fs::write(&combined_path, bootstrap_sources()).expect("write combined source");
    let executable = dir.join(if cfg!(windows) { "tess.exe" } else { "tess" });
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&combined_path)
        .output()
        .expect("build bootstrap frontend");
    assert!(
        output.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(executable)
}

fn bootstrap() -> Option<&'static Path> {
    static BOOTSTRAP: OnceLock<Option<PathBuf>> = OnceLock::new();
    BOOTSTRAP
        .get_or_init(build_bootstrap)
        .as_ref()
        .map(PathBuf::as_path)
}

fn run(exe: &Path, args: &[&std::ffi::OsStr]) -> (i32, String, String) {
    let output = Command::new(exe)
        .args(args)
        .output()
        .expect("run bootstrap frontend");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
fn bootstrap_test_runner_reports_tap_and_json() {
    let Some(exe) = bootstrap() else { return };
    let ok = fixture("test/ok.tess");
    let (code, stdout, _) = run(exe, &[std::ffi::OsStr::new("test"), ok.as_os_str()]);
    assert_eq!(code, 0, "stdout: {stdout}");
    assert!(stdout.contains("TAP version 13"), "{stdout}");
    assert!(stdout.contains("1..2"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("ok 2 - negates"), "{stdout}");

    let fail = fixture("test/fail.tess");
    let (code, stdout, _) = run(exe, &[std::ffi::OsStr::new("test"), fail.as_os_str()]);
    assert_eq!(code, 1, "stdout: {stdout}");
    assert!(stdout.contains("not ok 2 - fails"), "{stdout}");
    assert!(stdout.contains("ok 3 - again"), "{stdout}");

    let format = std::ffi::OsStr::new("--format=json");
    let (code, stdout, _) = run(
        exe,
        &[std::ffi::OsStr::new("test"), format, fail.as_os_str()],
    );
    assert_eq!(code, 1, "stdout: {stdout}");
    assert!(stdout.contains("\"status\":\"failed\""), "{stdout}");
    assert_eq!(stdout.matches("\"status\":\"ok\"").count(), 2, "{stdout}");
}

#[test]
fn bootstrap_test_emit_llvm_keeps_ir() {
    let Some(exe) = bootstrap() else { return };
    let ok = fixture("test/ok.tess");
    let emit = std::ffi::OsStr::new("--emit-llvm");
    let (code, stdout, stderr) = run(exe, &[std::ffi::OsStr::new("test"), emit, ok.as_os_str()]);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("TAP version 13"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(
        !stdout.contains("emitted"),
        "emitted must go to stderr so the TAP stream stays clean: {stdout}"
    );
    let ll_path = stderr
        .lines()
        .find_map(|line| line.strip_prefix("emitted "))
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .expect("stderr should report the emitted IR path");
    assert!(
        ll_path.exists(),
        "emitted IR must be kept: {}",
        ll_path.display()
    );
    let ir = fs::read_to_string(&ll_path).expect("read emitted test IR");
    assert!(ir.contains("define"), "unexpected IR: {ir}");
    let _ = fs::remove_file(&ll_path);
}

#[test]
fn bootstrap_test_concurrent_suites_do_not_collide() {
    let Some(exe) = bootstrap() else { return };
    let dir = temp_dir("test-concurrent");
    let first_source = dir.join("suite_a.tess");
    let second_source = dir.join("suite_b.tess");
    fs::copy(fixture("test/ok.tess"), &first_source).expect("copy first suite");
    fs::copy(fixture("test/ok.tess"), &second_source).expect("copy second suite");

    let spawn_suite = |source: &Path| {
        Command::new(exe)
            .arg("test")
            .arg(source)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tess test")
    };
    let first = spawn_suite(&first_source);
    let second = spawn_suite(&second_source);
    let first_output = first.wait_with_output().expect("wait first suite");
    let second_output = second.wait_with_output().expect("wait second suite");

    for (label, output) in [("first", &first_output), ("second", &second_output)] {
        let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
        let stderr = normalize(&String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            output.status.code(),
            Some(0),
            "{label} suite failed\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert!(stdout.contains("TAP version 13"), "{label}: {stdout}");
        assert!(stdout.contains("ok 1 - adds"), "{label}: {stdout}");
        assert!(stdout.contains("ok 2 - negates"), "{label}: {stdout}");
    }
}

#[test]
fn bootstrap_fmt_matches_golden_and_is_idempotent() {
    let Some(exe) = bootstrap() else { return };
    let dir = temp_dir("fmt");
    let target = dir.join("messy.tess");
    fs::copy(fixture("fmt/messy.tess"), &target).expect("copy messy fixture");

    let (code, stdout, stderr) = run(exe, &[std::ffi::OsStr::new("fmt"), target.as_os_str()]);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let formatted = fs::read_to_string(&target).expect("read formatted");
    let expected = fs::read_to_string(fixture("fmt/messy.expected.tess")).expect("read golden");
    assert_eq!(normalize(&formatted), normalize(&expected));

    let (code, _, _) = run(exe, &[std::ffi::OsStr::new("fmt"), target.as_os_str()]);
    assert_eq!(code, 0);
    let again = fs::read_to_string(&target).expect("read formatted again");
    assert_eq!(formatted, again, "fmt must be idempotent");

    let check = std::ffi::OsStr::new("--check");
    let (code, stdout, _) = run(
        exe,
        &[std::ffi::OsStr::new("fmt"), check, target.as_os_str()],
    );
    assert_eq!(code, 0, "formatted file must pass --check: {stdout}");

    fs::copy(fixture("fmt/messy.tess"), &target).expect("copy messy fixture again");
    let (code, stdout, _) = run(
        exe,
        &[std::ffi::OsStr::new("fmt"), check, target.as_os_str()],
    );
    assert_eq!(code, 1, "unformatted file must fail --check: {stdout}");
    assert!(stdout.contains("messy.tess"), "{stdout}");
}

#[test]
fn bootstrap_doc_renders_markdown_and_html() {
    let Some(exe) = bootstrap() else { return };
    let dir = fixture("doc");
    let (code, stdout, stderr) = run(exe, &[std::ffi::OsStr::new("doc"), dir.as_os_str()]);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("# library"), "{stdout}");
    assert!(stdout.contains("## Structs"), "{stdout}");
    assert!(stdout.contains("### Point"), "{stdout}");
    assert!(stdout.contains("A point in 2D space."), "{stdout}");
    assert!(
        stdout.contains("```tess\nstruct Point { x: Int, y: Int }\n```"),
        "{stdout}"
    );

    let html_fixture = fixture("m8/doc_html.tess");
    let format = std::ffi::OsStr::new("--format=html");
    let (code, stdout, _) = run(
        exe,
        &[
            std::ffi::OsStr::new("doc"),
            format,
            html_fixture.as_os_str(),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}");
    assert!(stdout.contains("<h1>doc_html</h1>"), "{stdout}");
    assert!(
        stdout.contains("&lt;tag&gt; &amp; &quot;quotes&quot;"),
        "{stdout}"
    );
    assert!(stdout.contains("<h3>Widget</h3>"), "{stdout}");
    assert!(stdout.contains("<h4>len</h4>"), "{stdout}");

    let out_dir = temp_dir("doc-out");
    let output = std::ffi::OsStr::new("-o");
    let (code, stdout, _) = run(
        exe,
        &[
            std::ffi::OsStr::new("doc"),
            output,
            out_dir.as_os_str(),
            dir.as_os_str(),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}");
    let written = out_dir.join("library.md");
    assert!(written.is_file(), "expected {}", written.display());
    let text = fs::read_to_string(&written).expect("read generated doc");
    assert!(text.contains("# library"));
}

#[test]
fn bootstrap_check_recurses_directories() {
    let Some(exe) = bootstrap() else { return };
    let syntax = std::ffi::OsStr::new("--syntax-only");
    let ok = fixture("types/ok");
    let (code, _, stderr) = run(
        exe,
        &[std::ffi::OsStr::new("check"), syntax, ok.as_os_str()],
    );
    assert_eq!(code, 0, "stderr: {stderr}");

    let err = fixture("err");
    let (code, _, _) = run(
        exe,
        &[std::ffi::OsStr::new("check"), syntax, err.as_os_str()],
    );
    assert_eq!(code, 1);

    let missing = temp_dir("missing").join("nope.tess");
    let (code, _, stderr) = run(
        exe,
        &[std::ffi::OsStr::new("check"), syntax, missing.as_os_str()],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
}

#[test]
fn bootstrap_json_errors_report_structured_panics() {
    let Some(exe) = bootstrap() else { return };
    let dir = temp_dir("json-errors");
    let target = dir.join("panic.exe");
    let json_errors = std::ffi::OsStr::new("--json-errors");
    let output = std::ffi::OsStr::new("-o");
    let source = fixture("run/err/panic.tess");
    let (code, stdout, stderr) = run(
        exe,
        &[
            std::ffi::OsStr::new("build"),
            json_errors,
            output,
            target.as_os_str(),
            source.as_os_str(),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let output = Command::new(&target).output().expect("run panic fixture");
    assert!(!output.status.success());
    let stderr = normalize(&String::from_utf8_lossy(&output.stderr));
    assert!(stderr.contains("\"code\":\"R1003\""), "{stderr}");
    assert!(stderr.contains("\"stack\""), "{stderr}");
    assert!(stderr.contains("\"line\":2"), "{stderr}");
}

#[test]
fn bootstrap_debug_emits_dwarf_line_tables() {
    let Some(exe) = bootstrap() else { return };
    let dir = temp_dir("debug");
    let target = dir.join("hello.exe");
    let debug = std::ffi::OsStr::new("--debug");
    let emit = std::ffi::OsStr::new("--emit-llvm");
    let output = std::ffi::OsStr::new("-o");
    let source = fixture("types/ok/hello.tess");
    let (code, stdout, stderr) = run(
        exe,
        &[
            std::ffi::OsStr::new("build"),
            debug,
            emit,
            output,
            target.as_os_str(),
            source.as_os_str(),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        target.exists(),
        "--emit-llvm must also link the executable in a single build"
    );
    let ll = fs::read_to_string(target.with_extension("ll")).expect("read emitted IR");
    assert!(ll.contains("!llvm.dbg.cu"), "missing compile unit");
    assert!(ll.contains("!DILocation"), "missing debug locations");

    let Some(clang) = tessc::codegen::find_clang() else {
        return;
    };
    let objdump = clang.parent().map(|parent| {
        parent.join(if cfg!(windows) {
            "llvm-objdump.exe"
        } else {
            "llvm-objdump"
        })
    });
    let Some(objdump) = objdump.filter(|path| path.is_file()) else {
        return;
    };
    let sections = Command::new(objdump)
        .arg("--section-headers")
        .arg(&target)
        .output()
        .expect("run llvm-objdump");
    let text = normalize(&String::from_utf8_lossy(&sections.stdout));
    assert!(text.contains(".debug_info"), "{text}");
    assert!(text.contains(".debug_line"), "{text}");
}

#[test]
fn bootstrap_run_passes_debug_and_json_errors() {
    let Some(exe) = bootstrap() else { return };

    // `--json-errors` must reach the generated program, and the isolated build
    // must not leave artifacts next to the source.
    let panic_source = fixture("run/err/panic.tess");
    let (code, stdout, stderr) = run(
        exe,
        &[
            std::ffi::OsStr::new("run"),
            std::ffi::OsStr::new("--json-errors"),
            panic_source.as_os_str(),
        ],
    );
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("\"code\":\"R1003\""), "{stderr}");
    assert!(stderr.contains("\"stack\""), "{stderr}");
    assert!(stderr.contains("\"line\":2"), "{stderr}");
    assert!(!fixture("run/err/panic.exe").exists());
    assert!(!fixture("run/err/panic.ll").exists());
    assert!(!fixture("run/err/panic").exists());

    // Default run output is discarded: nothing lands in the source directory.
    let hello_source = fixture("types/ok/hello.tess");
    let (code, stdout, stderr) = run(
        exe,
        &[std::ffi::OsStr::new("run"), hello_source.as_os_str()],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("Hello, Tess!"), "{stdout}");
    assert!(!fixture("types/ok/hello.exe").exists());
    assert!(!fixture("types/ok/hello.ll").exists());
    assert!(!fixture("types/ok/hello").exists());

    // `--debug` must reach codegen; `-o` keeps the artifacts for inspection.
    let dir = temp_dir("run-debug");
    let target = dir.join("debug.exe");
    let (code, stdout, stderr) = run(
        exe,
        &[
            std::ffi::OsStr::new("run"),
            std::ffi::OsStr::new("--debug"),
            std::ffi::OsStr::new("-o"),
            target.as_os_str(),
            hello_source.as_os_str(),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(target.exists(), "run -o must keep the executable");
    let ll = fs::read_to_string(target.with_extension("ll")).expect("read run IR");
    assert!(ll.contains("!llvm.dbg.cu"), "missing compile unit");
    assert!(ll.contains("!DILocation"), "missing debug locations");

    let Some(clang) = tessc::codegen::find_clang() else {
        return;
    };
    let objdump = clang.parent().map(|parent| {
        parent.join(if cfg!(windows) {
            "llvm-objdump.exe"
        } else {
            "llvm-objdump"
        })
    });
    let Some(objdump) = objdump.filter(|path| path.is_file()) else {
        return;
    };
    let sections = Command::new(objdump)
        .arg("--section-headers")
        .arg(&target)
        .output()
        .expect("run llvm-objdump");
    let text = normalize(&String::from_utf8_lossy(&sections.stdout));
    assert!(text.contains(".debug_info"), "{text}");
    assert!(text.contains(".debug_line"), "{text}");
}

fn build_fixture(compiler: &Path, relative: &str, label: &str) -> PathBuf {
    let dir = temp_dir(label);
    let target = dir.join(if cfg!(windows) {
        "std-io.exe"
    } else {
        "std-io"
    });
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture(relative))
        .env(
            "TESS_RUNTIME_C",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("runtime.c"),
        );
    if let Some(clang) = tessc::codegen::find_clang() {
        command.env("TESS_CLANG", clang);
    }
    let output = command
        .output()
        .expect("build std::io fixture with compiler");
    assert!(
        output.status.success(),
        "building {relative} with {} failed:\n{}{}",
        compiler.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    target
}

fn run_with_stdin(exe: &Path, input: &str) -> (i32, String, String) {
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn std::io fixture");
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        stdin
            .write_all(input.as_bytes())
            .expect("write fixture stdin");
    }
    let output = child.wait_with_output().expect("wait for std::io fixture");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
fn bootstrap_std_io_matches_reference() {
    let Some(bootstrap) = bootstrap() else { return };
    let reference_compiler = Path::new(env!("CARGO_BIN_EXE_tessc"));
    let reference = build_fixture(reference_compiler, "run/m8/std_io.tess", "std-io-reference");
    let compiled = build_fixture(bootstrap, "run/m8/std_io.tess", "std-io-bootstrap");

    let input = "hello io\n";
    let expected = run_with_stdin(&reference, input);
    let actual = run_with_stdin(&compiled, input);
    assert_eq!(actual, expected, "std::io output mismatch");
    assert_eq!(expected.0, 0, "stderr: {}", expected.2);
    assert_eq!(expected.1, "handles 0 1 2\nio-out:hello io\n");
    assert_eq!(expected.2, "io-err:hello io\n");
}

#[test]
fn bootstrap_dap_completes_initialize_handshake() {
    let Some(exe) = bootstrap() else { return };
    if tessc::dap::find_lldb_dap().is_none() {
        eprintln!("skipping DAP test: lldb-dap not found");
        return;
    }
    let mut child = Command::new(exe)
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tess dap");
    let body = "{\"seq\":1,\"type\":\"request\",\"command\":\"initialize\",\"arguments\":{\"clientID\":\"tess-m8\",\"adapterID\":\"lldb\",\"linesStartAt1\":true,\"columnsStartAt1\":true}}";
    let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        stdin.write_all(frame.as_bytes()).expect("write initialize");
    }

    let mut stdout = child.stdout.take().expect("child stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    let output = receiver.recv_timeout(Duration::from_secs(20));
    let _ = child.kill();
    let _ = child.wait();
    let output = output.expect("timed out waiting for DAP response");
    let text = normalize(&String::from_utf8_lossy(&output));
    assert!(text.contains("\"command\":\"initialize\""), "{text}");
    assert!(text.contains("\"success\":true"), "{text}");
}
