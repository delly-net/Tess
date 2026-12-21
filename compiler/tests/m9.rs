//! Integration tests for M9: runtime safety consistency (P0-2).
//!
//! Each negative fixture is built twice — once with the Rust reference
//! compiler (`tessrc`) and once with the bootstrap compiler (`tessc`) — and the
//! resulting executables are run. The panic code, source location and exit
//! code must agree. Since v0.5 M24 both compilers use the self-hosted MIR
//! backend and `libtessrt.a`, so no LLVM IR is inspected.

// Windows bootstrap builds cannot read `TESS_LINK`/`TESS_RUNTIME_ARCHIVE`
// because the Win64 `tess_set_args` shim passes `envp = 0` (documented M22M
// boundary). These end-to-end bootstrap tests therefore run on Linux x86-64.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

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

/// v0.5 M24: the bootstrap uses the self-hosted MIR backend on x86-64
/// Linux and Windows, so the historical clang skip gate is gone.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

fn runtime_archive() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("runtime")
        .join("prebuilt")
        .join(if cfg!(windows) {
            "x86_64-pc-windows-msvc"
        } else {
            "x86_64-unknown-linux-gnu"
        })
        .join(if cfg!(windows) { "tessrt.lib" } else { "libtessrt.a" })
}

/// Point the bootstrap's self-hosted link step at the built tools.
fn bootstrap_env(command: &mut Command) {
    command
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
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

/// v0.4: the bootstrap sources are a module graph; `90_main.tess` is its root.
fn bootstrap_entry() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess")
}

fn build_bootstrap() -> Option<PathBuf> {
    if !native_backend_available() {
        eprintln!("skipping bootstrap runtime-safety test: unsupported host");
        return None;
    }
    let dir = temp_dir("bootstrap");
    let entry = bootstrap_entry();
    let executable = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&entry)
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
        .arg(fixture(relative));
    bootstrap_env(&mut command);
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

#[test]
fn runtime_safety_matches_reference() {
    let Some(bootstrap) = build_bootstrap() else {
        return;
    };

    // (fixture, expected panic code)
    let cases: &[(&str, &str)] = &[
        ("run/err/overflow.tess", "R1001"),
        ("run/err/divzero.tess", "R1003"),
        ("run/err/bounds.tess", "R1002"),
        ("run/err/cast_overflow.tess", "R1001"),
        ("run/err/float_cast_overflow.tess", "R1001"),
    ];

    for (relative, expected_code) in cases {
        let reference = build_and_run(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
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
    }
}
