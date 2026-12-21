//! Integration tests for M3: aggregates, generics, standard runtime and the
//! test runner. Native-execution tests require an x86-64 Linux/Windows host;
//! other hosts skip them explicitly (v0.5 M24).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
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

fn run_fixture(relative: &str, args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command.arg("run").arg(fixture(relative));
    if !args.is_empty() {
        command.arg("--");
        command.args(args);
    }
    let output = command.output().expect("run tessrc");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

fn run_test_command(relative: &str, extra: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command.arg("test").arg(fixture(relative));
    command.args(extra);
    let output = command.output().expect("run tessrc test");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
fn struct_methods_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/struct_impl.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "2");
}

#[test]
fn enums_and_nested_patterns_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/enum_match.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "inner 3\nempty\nyes\n");
}

#[test]
fn result_propagation_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/option_result.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "value=42\n");
}

#[test]
fn arrays_for_and_patterns_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/arrays_for.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout,
        "total=10\nv=20\nmissing\ni=0\ni=1\ni=2\nlen=2 first=5\nnine\n"
    );
}

#[test]
fn array_copies_have_value_semantics() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/array_value_semantics.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "1 9\n2 3\n");
}

#[test]
fn recursive_enums_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/recursive_enum.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "6");
}

#[test]
fn generic_monomorphisation_and_trait_dispatch_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/generic_trait.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "daily: 12 lines\n");
}

#[test]
fn cli_args_and_result_main_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/std_args.tess", &["Alice"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "Hello, Alice!");

    let (code, _stdout, stderr) = run_fixture("run/m3/std_args.tess", &[]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("usage: greet <name>") && stderr.contains("error: missing argument"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn std_fs_roundtrip_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let path = std::env::temp_dir().join(format!("tess-m3-fs-{}.txt", std::process::id()));
    let _ = fs::remove_file(&path);
    let (code, stdout, stderr) = run_fixture("run/m3/std_fs.tess", &[&path.to_string_lossy()]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "tess fs");
    assert_eq!(fs::read_to_string(&path).expect("written file"), "tess fs");
    let _ = fs::remove_file(&path);
}

#[test]
fn spec_command_help_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m3/spec_command.tess", &[]);
    assert_eq!(code, 0);
    assert_eq!(stdout, "");
    assert!(
        stderr.contains("usage: tool read <path>"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn spec_command_read_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let path = std::env::temp_dir().join(format!("tess-m3-read-{}.txt", std::process::id()));
    fs::write(&path, "payload").expect("write fixture");
    let (code, stdout, stderr) = run_fixture(
        "run/m3/spec_command.tess",
        &["read", &path.to_string_lossy()],
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "payload");
}

#[test]
fn tess_test_reports_tap() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_test_command("test/ok.tess", &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.starts_with("TAP version 13\n1..2\n"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("ok 2 - negates"), "{stdout}");
}

#[test]
fn tess_test_isolates_failures() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_test_command("test/fail.tess", &[]);
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("not ok 2 - fails"), "{stdout}");
    assert!(stdout.contains("ok 3 - again"), "{stdout}");
}

#[test]
fn tess_test_reports_json() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_test_command("test/fail.tess", &["--format=json"]);
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(stdout.contains("\"status\":\"ok\""), "{stdout}");
    assert!(stdout.contains("\"status\":\"failed\""), "{stdout}");
    assert!(stdout.contains("\"name\":\"fails\""), "{stdout}");
}
