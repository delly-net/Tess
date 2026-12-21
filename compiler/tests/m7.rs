//! Integration tests for M7: code generation in the Tess bootstrap compiler.
//!
//! Since v0.5 M24 the bootstrap builds and runs entirely through the
//! self-hosted MIR backend, assembler, object writer, `tess-link` and the
//! `libtessrt.a` runtime archive. These tests build the bootstrap with the
//! Rust reference compiler, then compile and run a language corpus with it.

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
    let dir = std::env::temp_dir().join(format!("tess-m7-{label}-{}-{stamp}", std::process::id()));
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
        eprintln!("skipping bootstrap codegen test: unsupported host");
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
        "m7bin.exe"
    } else {
        "m7bin"
    }
}

struct RunResult {
    code: i32,
    stdout: String,
}

fn run_fixture(executable: &Path, relative: &str, extra_args: &[&str]) -> RunResult {
    let dir = temp_dir("run");
    let target = dir.join(exe_name());
    let mut command = Command::new(executable);
    command
        .arg("run")
        .arg("-o")
        .arg(&target)
        .arg(fixture(relative));
    bootstrap_env(&mut command);
    if !extra_args.is_empty() {
        command.arg("--");
        for arg in extra_args {
            command.arg(arg);
        }
    }
    let output = command.output().expect("run bootstrap fixture");
    RunResult {
        code: output.status.code().unwrap_or(-1),
        stdout: normalize(&String::from_utf8_lossy(&output.stdout)),
    }
}

#[test]
fn bootstrap_compiles_and_runs_language_subset() {
    let Some(executable) = build_bootstrap() else {
        return;
    };

    let cases: &[(&str, &str)] = &[
        ("run/m7/basics.tess", "5 13\n"),
        ("run/m7/struct_impl.tess", "2"),
        ("run/m7/enum_match.tess", "inner 3\nempty\nyes\n"),
        (
            "run/m7/arrays_for.tess",
            "total=10\nv=20\nmissing\ni=0\ni=1\ni=2\nlen=2 first=5\nnine\n",
        ),
        ("run/m7/option_result.tess", "value=42\n"),
        ("run/m7/generic_trait.tess", "daily: 12 lines\n"),
        ("run/m7/recursive_enum.tess", "6"),
        ("run/m7/cow_array.tess", "0,99,111\n4,5\n1 42\n54\n"),
        ("run/m7/cow_strings.tess", "2 3 a z\nabc\naq\ny\n"),
        ("run/m7/arc_strings.tess", "30001\n"),
        ("run/m7/arc_arrays.tess", "10050095000\n"),
        ("run/m7/arc_nested.tess", "50092802\n"),
        (
            "run/m7/float_char.tess",
            "sum=8 ratio=2.25 neg=-3.5 ch=A next=B code=65\n1.5 A\nmatch=A\n",
        ),
        ("run/m7/lambda_unsafe.tess", "42\n10\n42\n11\nunsafe\n"),
    ];

    for (relative, expected) in cases {
        let result = run_fixture(&executable, relative, &[]);
        assert_eq!(result.code, 0, "fixture {relative} exited non-zero");
        assert_eq!(result.stdout, *expected, "fixture {relative} stdout");
    }
}

#[test]
fn bootstrap_reports_build_errors() {
    let Some(executable) = build_bootstrap() else {
        return;
    };
    let dir = temp_dir("err");
    let target = dir.join(exe_name());
    let mut command = Command::new(&executable);
    command
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/m7/err/syntax_error.tess"));
    bootstrap_env(&mut command);
    let output = command.output().expect("build error fixture");
    assert!(
        !output.status.success(),
        "invalid source must fail to build"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("error[E"),
        "expected a diagnostic on stderr"
    );

    let mut capture_command = Command::new(&executable);
    capture_command
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/m7/err/lambda_capture.tess"));
    bootstrap_env(&mut capture_command);
    let capture = capture_command
        .output()
        .expect("build lambda capture fixture");
    assert!(
        !capture.status.success(),
        "capturing lambdas must fail to build"
    );
    assert!(
        String::from_utf8_lossy(&capture.stderr).contains("E4008"),
        "expected E4008 for a capturing lambda, got: {}",
        String::from_utf8_lossy(&capture.stderr)
    );
}
