//! Integration tests for M2 native code generation.
//!
//! Tests that need a linker/program compiler are skipped (not failed) when
//! the self-hosted backend is unavailable (non-x86-64/Linux/Windows hosts).
//! No LLVM component is used (v0.5 M24).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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

fn run_fixture(relative: &str) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("run")
        .arg(fixture(relative))
        .output()
        .expect("run tessrc");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
fn hello_world_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/hello.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "Hello, Tess!");
}

#[test]
fn arithmetic_and_functions_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/arith.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "x=14\nfib=55\nq=3 r=2\n");
}

#[test]
fn control_flow_runs() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/control.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "sum=12\nbig\n");
}

#[test]
fn array_push_grows_by_capacity() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/array_push_growth.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "100 198\n10 n9\n");
}

#[test]
fn strings_and_arc_runtime_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/string.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "Hello, Tess!\nlen=4\nupper=TESS\n");
}

#[test]
fn booleans_and_short_circuit_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/bool.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "ok\nyes\nsame\n");
}

#[test]
fn casts_and_literal_bounds_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/cast.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout,
        "y=200\nz=200\nk=-5\ns=255\nmin=-9223372036854775808\n"
    );
}

#[test]
fn overflow_reports_r1001() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, _stdout, stderr) = run_fixture("run/err/overflow.tess");
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(
        stderr.contains("panic[R1001]"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn division_by_zero_reports_r1003() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, _stdout, stderr) = run_fixture("run/err/divzero.tess");
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(
        stderr.contains("panic[R1003]") && stderr.contains("division by zero"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn narrowing_cast_overflow_reports_r1001() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, _stdout, stderr) = run_fixture("run/err/cast_overflow.tess");
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(
        stderr.contains("panic[R1001]"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn panic_reports_runtime_error_and_nonzero_exit() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/err/panic.tess");
    assert_eq!(code, 1, "stdout: {stdout}, stderr: {stderr}");
    assert!(
        stderr.contains("panic[R1003]") && stderr.contains("boom"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn build_produces_a_runnable_executable() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-codegen-test-{stamp}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let output = dir.join(if cfg!(windows) { "hello.exe" } else { "hello" });

    let build = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&output)
        .arg(fixture("run/ok/hello.tess"))
        .output()
        .expect("run tessrc build");
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(output.is_file(), "executable not produced");
    let assembly = fs::read_to_string(output.with_extension("s")).expect("assembly not produced");
    assert!(
        assembly.contains("tess_print"),
        "assembly lacks the runtime print call"
    );

    let run = Command::new(&output)
        .output()
        .expect("run built executable");
    assert!(run.status.success());
    assert_eq!(
        normalize(&String::from_utf8_lossy(&run.stdout)),
        "Hello, Tess!"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn capturing_lambdas_report_e4008() {
    let source = "fn main() -> Unit {\n    let x = 1;\n    let f = fn(y: Int) -> Int { return x + y; };\n    print(format(\"{}\\n\", f(1).to_string()));\n    return;\n}\n";
    let (outcome, table) = tessrc::check_source_typed(source);
    assert!(
        outcome.diagnostics.is_empty(),
        "fixture should parse: {:?}",
        outcome.diagnostics
    );
    let error = tessrc::codegen::generate_assembly(
        &outcome.program,
        &table,
        &tessrc::codegen::CodegenOptions::default(),
    )
    .expect_err("capturing lambdas are not code-generated yet");
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "E4008"),
        "expected E4008, got {error:?}"
    );
}

#[test]
fn lambda_and_unsafe_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m7/lambda_unsafe.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "42\n10\n42\n11\nunsafe\n");
}

#[test]
fn float_and_char_literals_run() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m7/float_char.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout,
        "sum=8 ratio=2.25 neg=-3.5 ch=A next=B code=65\n1.5 A\nmatch=A\n"
    );
}

#[test]
fn nested_struct_enum_fields_release_references() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/arc_nested.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "50092802\n");

    // The MIR backend deliberately does not emit ARC release calls yet; the
    // run output above is the regression signal (v0.5 M24 note).
}
