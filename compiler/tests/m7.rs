//! Integration tests for M7: code generation in the Tess bootstrap compiler.
//!
//! The bootstrap binary gains `build`/`run`, emits textual LLVM IR and links it
//! with `runtime.c` via clang. These tests build the bootstrap with the Rust
//! reference compiler, then compile and run a language corpus with it. Tests
//! are skipped (not failed) when clang is unavailable.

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
    let dir = std::env::temp_dir().join(format!("tess-m7-{label}-{}-{stamp}", std::process::id()));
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
        eprintln!("skipping bootstrap codegen test: clang not found");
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
        .arg(fixture(relative))
        .env("TESS_RUNTIME_C", runtime_path());
    if let Some(clang) = tessc::codegen::find_clang() {
        command.env("TESS_CLANG", clang);
    }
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
fn bootstrap_emits_llvm_ir() {
    let Some(executable) = build_bootstrap() else {
        return;
    };
    let dir = temp_dir("ir");
    let target = dir.join(if cfg!(windows) { "m7ir.exe" } else { "m7ir" });
    let output = Command::new(&executable)
        .arg("build")
        .arg("--emit-llvm")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/m7/basics.tess"))
        .env("TESS_RUNTIME_C", runtime_path())
        .output()
        .expect("emit llvm");
    assert!(
        output.status.success(),
        "emit-llvm failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        target.exists(),
        "--emit-llvm must also link the executable, not only emit the IR"
    );
    let ll_path = target.with_extension("ll");
    let text = fs::read_to_string(&ll_path).expect("read emitted LLVM IR");
    assert!(text.contains("define i32 @main"), "main wrapper missing");
    assert!(
        text.contains("define i64 @tess_fn_add"),
        "add not generated"
    );
    assert!(text.contains("@tess_print"), "runtime print call missing");
}

#[test]
fn bootstrap_emits_arc_release_calls() {
    let Some(executable) = build_bootstrap() else {
        return;
    };
    let dir = temp_dir("arc-ir");
    let cases: &[(&str, &str)] = &[
        ("run/m7/arc_strings.tess", "@tess_str_release"),
        ("run/m7/arc_arrays.tess", "@tess_array_release"),
        ("run/m7/arc_nested.tess", "@tess_array_release"),
    ];
    for (relative, needle) in cases {
        let target = dir.join(if cfg!(windows) { "arcur.exe" } else { "arcur" });
        let output = Command::new(&executable)
            .arg("build")
            .arg("--llvm-only")
            .arg("-o")
            .arg(&target)
            .arg(fixture(relative))
            .env("TESS_RUNTIME_C", runtime_path())
            .output()
            .expect("emit llvm for ARC fixture");
        assert!(
            output.status.success(),
            "--llvm-only failed for {relative}:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !target.exists(),
            "--llvm-only must not link an executable for {relative}"
        );
        let ll_path = target.with_extension("ll");
        let text = fs::read_to_string(&ll_path).expect("read emitted LLVM IR");
        assert!(
            text.contains(needle),
            "{relative} IR is missing {needle}"
        );
    }
}

#[test]
fn bootstrap_builds_without_external_runtime() {
    let Some(executable) = build_bootstrap() else {
        return;
    };
    let dir = temp_dir("no-runtime");
    let target = dir.join(exe_name());
    let mut command = Command::new(&executable);
    command
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture("types/ok/hello.tess"))
        .current_dir(&dir)
        .env_remove("TESS_RUNTIME_C");
    if let Some(clang) = tessc::codegen::find_clang() {
        command.env("TESS_CLANG", clang);
    }
    let output = command.output().expect("build without external runtime.c");
    assert!(
        output.status.success(),
        "build without TESS_RUNTIME_C failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        target.exists(),
        "expected executable at {}",
        target.display()
    );

    let run = Command::new(&target)
        .output()
        .expect("run binary built with embedded runtime");
    assert!(
        run.status.success(),
        "binary built with embedded runtime failed"
    );
    assert_eq!(
        normalize(&String::from_utf8_lossy(&run.stdout)),
        "Hello, Tess!"
    );
}

fn escape_tess(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

#[test]
fn embedded_runtime_matches_runtime_c() {
    let generated_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("compiler-tess")
        .join("src")
        .join("85_runtime_src.tess");
    let generated = fs::read_to_string(&generated_path).expect("read generated embed");
    let source = fs::read_to_string(runtime_path()).expect("read runtime.c");
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let expected = format!("return \"{}\";", escape_tess(&source));
    assert!(
        generated.contains(&expected),
        "{} is stale; run compiler-tess/build.sh",
        generated_path.display()
    );
}

#[test]
fn bootstrap_reports_build_errors() {
    let Some(executable) = build_bootstrap() else {
        return;
    };
    let dir = temp_dir("err");
    let target = dir.join(exe_name());
    let output = Command::new(&executable)
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/m7/err/syntax_error.tess"))
        .env("TESS_RUNTIME_C", runtime_path())
        .output()
        .expect("build error fixture");
    assert!(
        !output.status.success(),
        "invalid source must fail to build"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("error[E"),
        "expected a diagnostic on stderr"
    );

    let capture = Command::new(&executable)
        .arg("build")
        .arg("-o")
        .arg(&target)
        .arg(fixture("run/m7/err/lambda_capture.tess"))
        .env("TESS_RUNTIME_C", runtime_path())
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
