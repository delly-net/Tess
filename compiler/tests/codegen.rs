//! Integration tests for M2 native code generation.
//!
//! Tests that need a linker/program compiler are skipped (not failed) when
//! `clang` cannot be found; the compiler itself may still be built against the
//! LLVM C API in that case only if LLVM is installed.

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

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

fn clang_available() -> bool {
    tessc::codegen::find_clang().is_some()
}

fn run_fixture(relative: &str) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("run")
        .arg(fixture(relative))
        .output()
        .expect("run tessc");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
fn hello_world_runs() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/hello.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "Hello, Tess!");
}

#[test]
fn arithmetic_and_functions_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/arith.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "x=14\nfib=55\nq=3 r=2\n");
}

#[test]
fn control_flow_runs() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/control.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "sum=12\nbig\n");
}

#[test]
fn array_push_grows_by_capacity() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/array_push_growth.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "100 198\n10 n9\n");
}

#[test]
fn strings_and_arc_runtime_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/string.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "Hello, Tess!\nlen=4\nupper=TESS\n");
}

#[test]
fn booleans_and_short_circuit_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/bool.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "ok\nyes\nsame\n");
}

#[test]
fn casts_and_literal_bounds_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-codegen-test-{stamp}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let output = dir.join(if cfg!(windows) { "hello.exe" } else { "hello" });

    let build = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build")
        .arg("--emit-llvm")
        .arg("-o")
        .arg(&output)
        .arg(fixture("run/ok/hello.tess"))
        .output()
        .expect("run tessc build");
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(output.is_file(), "executable not produced");
    assert!(
        output.with_extension("ll").is_file(),
        "LLVM IR not produced by --emit-llvm"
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
    let outcome = tessc::check_source(source);
    assert!(
        outcome.diagnostics.is_empty(),
        "fixture should parse: {:?}",
        outcome.diagnostics
    );
    let error = tessc::codegen::generate_llvm(&outcome.program, "unsupported")
        .expect_err("capturing lambdas are not code-generated yet");
    assert!(
        error.iter().any(|diagnostic| diagnostic.code == "E4008"),
        "expected E4008, got {error:?}"
    );
}

#[test]
fn lambda_and_unsafe_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/m7/lambda_unsafe.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "42\n10\n42\n11\nunsafe\n");
}

#[test]
fn float_and_char_literals_run() {
    if !clang_available() {
        eprintln!("skipping: clang not found");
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
    if !clang_available() {
        eprintln!("skipping: clang not found");
        return;
    }
    let (code, stdout, stderr) = run_fixture("run/ok/arc_nested.tess");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "50092802\n");

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-nested-arc-{stamp}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let target = dir.join(if cfg!(windows) {
        "nested.exe"
    } else {
        "nested"
    });
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build")
        .arg("--emit-llvm")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/ok/arc_nested.tess"))
        .output()
        .expect("emit nested ARC IR");
    assert!(
        output.status.success(),
        "emit-llvm failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ir = fs::read_to_string(target.with_extension("ll")).expect("read IR");
    assert!(ir.contains("@tess_str_release"), "missing string release");
    assert!(ir.contains("@tess_array_release"), "missing array release");
    let _ = fs::remove_dir_all(&dir);
}
