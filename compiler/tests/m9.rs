//! Integration tests for M9: runtime safety consistency (P0-2).
//!
//! Each negative fixture is built twice — once with the Rust reference
//! compiler (`tessc`) and once with the bootstrap compiler (`tess`) — and the
//! resulting executables are run. The panic code, source location and exit
//! code must agree, and the bootstrap IR must reference the runtime panic
//! helpers. Tests are skipped (not failed) when clang is unavailable.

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
    text.replace("\r\n", "\n").replace('\r', "")
}

fn clang_available() -> bool {
    tessc::codegen::find_clang().is_some()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m9-{label}-{}-{stamp}", std::process::id()));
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
        eprintln!("skipping bootstrap runtime-safety test: clang not found");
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
        .expect("build bootstrap compiler");
    assert!(
        output.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(executable)
}

fn runtime_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("runtime.c")
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "m9bin.exe"
    } else {
        "m9bin"
    }
}

struct Outcome {
    code: i32,
    stderr: String,
}

/// Build `relative` with `compiler` and execute the produced binary.
fn build_and_run(compiler: &Path, relative: &str, label: &str) -> Outcome {
    let dir = temp_dir(label);
    let target = dir.join(exe_name());
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture(relative))
        .env("TESS_RUNTIME_C", runtime_path());
    if let Some(clang) = tessc::codegen::find_clang() {
        command.env("TESS_CLANG", clang);
    }
    let output = command.output().expect("build runtime-safety fixture");
    assert!(
        output.status.success(),
        "building {relative} with {} failed:\n{}{}",
        compiler.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&target)
        .output()
        .expect("run runtime-safety fixture");
    Outcome {
        code: run.status.code().unwrap_or(-1),
        stderr: normalize(&String::from_utf8_lossy(&run.stderr)),
    }
}

fn panic_code(stderr: &str) -> Option<&str> {
    let start = stderr.find("panic[")? + "panic[".len();
    let end = start + stderr[start..].find(']')?;
    Some(&stderr[start..end])
}

fn panic_location(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .find_map(|line| line.trim().strip_prefix("--> "))
}

/// Emit IR for `relative` with the bootstrap compiler.
fn emit_ir(bootstrap: &Path, relative: &str, label: &str) -> String {
    let dir = temp_dir(label);
    let target = dir.join(if cfg!(windows) { "m9ir.exe" } else { "m9ir" });
    let mut command = Command::new(bootstrap);
    command
        .arg("build")
        .arg("--emit-llvm")
        .arg("-o")
        .arg(&target)
        .arg(fixture(relative))
        .env("TESS_RUNTIME_C", runtime_path());
    if let Some(clang) = tessc::codegen::find_clang() {
        command.env("TESS_CLANG", clang);
    }
    let output = command.output().expect("emit runtime-safety IR");
    assert!(
        output.status.success(),
        "emit-llvm for {relative} failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let ll_path = target.with_extension("ll");
    fs::read_to_string(&ll_path).expect("read emitted IR")
}

#[test]
fn runtime_safety_matches_reference() {
    let Some(bootstrap) = build_bootstrap() else {
        return;
    };

    // (fixture, expected panic code, bootstrap IR marker, optional IR marker)
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "run/err/overflow.tess",
            "R1001",
            "@llvm.sadd.with.overflow.i8",
            "call void @tess_panic_overflow()",
        ),
        (
            "run/err/divzero.tess",
            "R1003",
            "call void @tess_panic_div_zero()",
            "",
        ),
        (
            "run/err/bounds.tess",
            "R1002",
            "call void @tess_panic_bounds(i64",
            "",
        ),
        (
            "run/err/cast_overflow.tess",
            "R1001",
            "call void @tess_panic_overflow()",
            "",
        ),
        (
            "run/err/float_cast_overflow.tess",
            "R1001",
            "fptosi",
            "call void @tess_panic_overflow()",
        ),
    ];

    for (relative, expected_code, ir_marker, ir_marker2) in cases {
        let reference = build_and_run(
            Path::new(env!("CARGO_BIN_EXE_tessc")),
            relative,
            "reference",
        );
        let boot = build_and_run(&bootstrap, relative, "bootstrap");

        assert_eq!(
            reference.code, 1,
            "{relative}: reference exit code, stderr:\n{}",
            reference.stderr
        );
        assert_eq!(
            boot.code, 1,
            "{relative}: bootstrap exit code, stderr:\n{}",
            boot.stderr
        );
        assert_eq!(
            panic_code(&reference.stderr),
            Some(*expected_code),
            "{relative}: reference panic code, stderr:\n{}",
            reference.stderr
        );
        assert_eq!(
            panic_code(&boot.stderr),
            Some(*expected_code),
            "{relative}: bootstrap panic code, stderr:\n{}",
            boot.stderr
        );
        assert_eq!(
            panic_location(&reference.stderr),
            panic_location(&boot.stderr),
            "{relative}: panic location differs\nreference:\n{}\nbootstrap:\n{}",
            reference.stderr,
            boot.stderr
        );

        let ir = emit_ir(&bootstrap, relative, "ir");
        assert!(
            ir.contains(ir_marker),
            "{relative}: IR missing `{ir_marker}`"
        );
        if !ir_marker2.is_empty() {
            assert!(
                ir.contains(ir_marker2),
                "{relative}: IR missing `{ir_marker2}`"
            );
        }
    }
}
