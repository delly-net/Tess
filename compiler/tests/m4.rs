//! Integration tests for M4: formatter, documentation, DWARF, structured
//! panics, DAP proxy and the CLI-oriented standard library subset. Tests that
//! need the self-hosted backend or `lldb-dap` are skipped when unavailable.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn read_fixture(relative: &str) -> String {
    fs::read_to_string(fixture(relative)).expect("read fixture")
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// v0.5 M24: the self-hosted MIR backend supports x86-64 Linux and Windows.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m4-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessc(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .args(args)
        .output()
        .expect("run tessc");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

fn run_fixture(relative: &str, args: &[&str]) -> (i32, String, String) {
    let path = fixture(relative);
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessc"));
    command.arg("run").arg(&path);
    if !args.is_empty() {
        command.arg("--");
        command.args(args);
    }
    let output = command.output().expect("run fixture");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

fn skip_without_native_backend() -> bool {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return true;
    }
    false
}

#[test]
fn fmt_matches_golden_and_is_idempotent() {
    let source = read_fixture("fmt/messy.tess");
    let formatted = tessc::fmt::format_source(&source).expect("format messy fixture");
    let expected = read_fixture("fmt/messy.expected.tess");
    assert_eq!(formatted, expected);
    let again = tessc::fmt::format_source(&formatted).expect("format twice");
    assert_eq!(again, formatted, "formatter must be idempotent");
    assert!(formatted.contains("//| module header comment"));
    assert!(formatted.contains("/// Adds two numbers."));
    assert!(formatted.contains("// trailing comment"));
    assert!(formatted.contains("/* block comment */"));
    assert!(!tessc::has_errors(&tessc::check_source(&formatted)));
}

#[test]
fn fmt_check_reports_then_accepts_formatted_files() {
    let dir = temp_dir("fmt-check");
    let path = dir.join("messy.tess");
    fs::copy(fixture("fmt/messy.tess"), &path).expect("copy fixture");
    let display = path.to_string_lossy().to_string();

    let (code, _, _) = tessc(&["fmt", "--check", &display]);
    assert_eq!(code, 1, "unformatted file should fail --check");

    let (code, _, stderr) = tessc(&["fmt", &display]);
    assert_eq!(code, 0, "fmt should succeed: {stderr}");

    let (code, stdout, _) = tessc(&["fmt", "--check", &display]);
    assert_eq!(code, 0);
    assert!(stdout.is_empty(), "formatted file should not be reported");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn doc_markdown_contains_docs_and_signatures() {
    let source = read_fixture("doc/library.tess");
    let text = tessc::doc::generate(&source, "library", tessc::doc::DocFormat::Markdown)
        .expect("generate markdown");
    assert!(text.contains("# library"));
    assert!(text.contains("A point in 2D space."));
    assert!(text.contains("fn add(a: Int, b: Int) -> Int"));
    assert!(text.contains("struct Point { x: Int, y: Int }"));
    assert!(text.contains("enum Color { Red, Green }"));
    assert!(text.contains("(private)"));
}

#[test]
fn doc_html_escapes_markup() {
    let source = "/// Uses <tag> & \"quotes\".\npub fn f() -> Unit {\n    return;\n}\n";
    let text =
        tessc::doc::generate(source, "m", tessc::doc::DocFormat::Html).expect("generate html");
    assert!(text.contains("&lt;tag&gt;"));
    assert!(text.contains("&amp;"));
    assert!(text.contains("&quot;"));
    assert!(text.contains("<!DOCTYPE html>"));
}

#[test]
fn panic_reports_location_and_tess_stack() {
    if skip_without_native_backend() {
        return;
    }
    let (code, _, stderr) = run_fixture("run/err/nested_panic.tess", &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("panic[R1003]: nested"), "stderr: {stderr}");
    assert!(stderr.contains("--> "), "missing location: {stderr}");
    assert!(stderr.contains("nested_panic.tess:2:5"), "stderr: {stderr}");
    assert!(stderr.contains("stack:"), "missing stack: {stderr}");
    assert!(stderr.contains("main at "), "stderr: {stderr}");
    assert!(stderr.contains("outer at "), "stderr: {stderr}");
    assert!(stderr.contains("inner at "), "stderr: {stderr}");
}

#[test]
fn bounds_panic_reports_index_and_length() {
    if skip_without_native_backend() {
        return;
    }
    let (code, _, stderr) = run_fixture("run/err/bounds.tess", &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("panic[R1002]"), "stderr: {stderr}");
    assert!(
        stderr.contains("index out of bounds: index 5, length 3"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("bounds.tess:3:"), "stderr: {stderr}");
}

#[test]
fn json_errors_emit_structured_panic() {
    if skip_without_native_backend() {
        return;
    }
    let dir = temp_dir("json-errors");
    let executable = dir.join("panic.exe");
    let executable_arg = executable.to_string_lossy().to_string();
    let source_arg = fixture("run/err/panic.tess").to_string_lossy().to_string();
    let (code, _, stderr) = tessc(&["build", "--json-errors", "-o", &executable_arg, &source_arg]);
    assert_eq!(code, 0, "build failed: {stderr}");
    let output = Command::new(&executable)
        .output()
        .expect("run panic program");
    assert_eq!(output.status.code(), Some(1));
    let stderr = normalize(&String::from_utf8_lossy(&output.stderr));
    assert!(
        stderr.starts_with("{\"code\":\"R1003\""),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("\"severity\":\"error\""));
    assert!(stderr.contains("\"span\":{\"file\":"));
    assert!(stderr.contains("\"notes\":[]"));
    assert!(stderr.contains("\"stack\":["));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn debug_build_emits_dwarf() {
    if skip_without_native_backend() {
        return;
    }
    let dir = temp_dir("dwarf");
    let executable = dir.join("hello.exe");
    let executable_arg = executable.to_string_lossy().to_string();
    let source_arg = fixture("run/ok/hello.tess").to_string_lossy().to_string();
    let (code, _, stderr) = tessc(&[
        "build",
        "--debug",
        "-o",
        &executable_arg,
        &source_arg,
    ]);
    assert_eq!(code, 0, "debug build failed: {stderr}");
    let binary = fs::read(&executable).expect("read binary");
    assert!(
        binary
            .windows(11)
            .any(|window| window == &b".debug_info"[..]),
        "binary lacks .debug_info section"
    );
    assert!(
        binary
            .windows(11)
            .any(|window| window == &b".debug_line"[..]),
        "binary lacks .debug_line section"
    );
    assert!(
        !dir.join("hello.ll").exists(),
        "the LLVM IR artifact was removed in v0.5"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn stdlib_string_and_vec_run() {
    if skip_without_native_backend() {
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m4/std_string_vec.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "1\nstring-vec-ok");
}

#[test]
fn stdlib_path_and_env_run() {
    if skip_without_native_backend() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("run")
        .arg(fixture("run/m4/std_path_env.tess"))
        .env("TESS_M4_ENV", "hello-env")
        .output()
        .expect("run path fixture");
    assert_eq!(output.status.code(), Some(0));
    let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
    // Windows `tess_cli_env` is documented as unset (M22M: Win64 start shim
    // passes `envp = 0`); the fixture prints `env-missing` there.
    if cfg!(windows) {
        assert_eq!(stdout, "src/main.tess\nmain.tess\nsrc\ntess\nenv-missing\n");
    } else {
        assert_eq!(stdout, "src/main.tess\nmain.tess\nsrc\ntess\nhello-env\n");
    }
}

#[test]
fn stdlib_fs_list_and_remove_run() {
    if skip_without_native_backend() {
        return;
    }
    let dir = temp_dir("fs");
    let argument = dir.to_string_lossy().to_string();
    let (code, stdout, stderr) = run_fixture("run/m4/std_fs_more.tess", &[&argument]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "fs-ok");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn stdlib_io_and_process_run() {
    if skip_without_native_backend() {
        return;
    }
    let child = env!("CARGO_BIN_EXE_tessc");
    let (code, stdout, stderr) = run_fixture("run/m4/std_io_process.tess", &[child]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "io-ok process-ok");
}

#[test]
fn stdlib_read_line_uses_stdin() {
    if skip_without_native_backend() {
        return;
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("run")
        .arg(fixture("run/m4/std_io_read_line.tess"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn read_line fixture");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"hello stdin\n")
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait read_line");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        normalize(&String::from_utf8_lossy(&output.stdout)),
        "hello stdin"
    );
}

#[test]
fn dap_initialize_handshake() {
    if tessc::dap::find_lldb_dap().is_none() {
        eprintln!("skipping: lldb-dap not found");
        return;
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("dap")
        .arg(fixture("run/ok/hello.tess"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tess dap");
    let body = br#"{"seq":1,"type":"request","command":"initialize","arguments":{"clientID":"tess-test","adapterID":"lldb"}}"#;
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        write!(stdin, "Content-Length: {}\r\n\r\n", body.len()).expect("write header");
        stdin.write_all(body).expect("write body");
        stdin.flush().expect("flush");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait dap");
    assert_eq!(output.status.code(), Some(0));
    let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
    assert!(stdout.starts_with("Content-Length:"), "stdout: {stdout}");
    assert!(stdout.contains("\"body\""), "stdout: {stdout}");
}
