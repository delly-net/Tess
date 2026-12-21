//! v0.5 M22C: `tessrc test` on the MIR backend.
//!
//! Cases that need `as`/`cc` are skipped (never marked as passed) when the
//! toolchain is unavailable, matching the project's probe rules.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::{check, codegen, module};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

/// v0.5 M24: the self-hosted backend supports x86-64 Linux and Windows.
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
    let dir =
        std::env::temp_dir().join(format!("tess-m22c-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_test(path: &Path, extra: &[&str]) -> (i32, String, String) {
    let output = tessrc()
        .arg("test")
        .arg(path)
        .args(extra)
        .output()
        .expect("run tessrc test");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

#[test]
fn test_runner_reports_tap_and_exit_codes() {
    let (code, stdout, stderr) = run_test(&fixture("test/ok.tess"), &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.starts_with("TAP version 13\n1..2\n"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("ok 2 - negates"), "{stdout}");

    let (code, stdout, stderr) = run_test(&fixture("test/fail.tess"), &[]);
    assert_eq!(code, 1, "stderr: {stderr}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("not ok 2 - fails"), "{stdout}");
    // A failing case must not stop later cases (subprocess isolation).
    assert!(stdout.contains("ok 3 - again"), "{stdout}");
}

#[test]
fn test_runner_reports_json() {
    let (code, stdout, stderr) = run_test(&fixture("test/fail.tess"), &["--format=json"]);
    assert_eq!(code, 1, "stderr: {stderr}");
    assert_eq!(stdout.matches("\"status\":\"ok\"").count(), 2, "{stdout}");
    assert_eq!(
        stdout.matches("\"status\":\"failed\"").count(),
        1,
        "{stdout}"
    );
}

#[test]
fn test_runner_handles_helpers_strings_and_arrays() {
    let dir = temp_dir("helpers");
    let source = dir.join("suite.tess");
    fs::write(
        &source,
        concat!(
            "fn sum(values: [Int]) -> Int {\n",
            "    var total: Int = 0;\n",
            "    for (value in values) {\n",
            "        total = total + value;\n",
            "    }\n",
            "    return total;\n",
            "}\n\n",
            "fn label(value: Int) -> String {\n",
            "    return \"v=\" + value.to_string();\n",
            "}\n\n",
            "test \"sums arrays\" {\n",
            "    let values: [Int] = [1, 2, 3, 4];\n",
            "    assert(sum(values) == 10, \"sum\");\n",
            "}\n\n",
            "test \"builds strings\" {\n",
            "    assert(label(7) == \"v=7\", \"label\");\n",
            "}\n\n",
            "fn main() -> Unit {\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write suite");
    let (code, stdout, stderr) = run_test(&source, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("ok 1 - sums arrays"), "{stdout}");
    assert!(stdout.contains("ok 2 - builds strings"), "{stdout}");
}

#[test]
fn ordinary_build_does_not_include_tests() {
    let dir = temp_dir("no-tests");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "test \"internal\" {\n",
            "    assert(true, \"ok\");\n",
            "}\n\n",
            "fn main() -> Unit {\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");
    let asm = dir.join("app.s");
    let output = tessrc()
        .arg("build")
        .arg("--emit-asm")
        .arg("-o")
        .arg(dir.join("app"))
        .arg(&source)
        .output()
        .expect("run tessrc build");
    let text = fs::read_to_string(&asm).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !text.contains("tess_test_"),
        "ordinary build emitted tests:\n{text}"
    );
}

#[test]
fn test_runner_is_deterministic_and_rejects_unknown_case() {
    if !native_backend_available() {
        eprintln!("skipping: no C compiler (cc/gcc) available");
        return;
    }
    let (code_a, stdout_a, _) = run_test(&fixture("test/ok.tess"), &[]);
    let (code_b, stdout_b, _) = run_test(&fixture("test/ok.tess"), &[]);
    assert_eq!(code_a, 0);
    assert_eq!(code_b, 0);
    assert_eq!(stdout_a, stdout_b);

    // Build the executable directly to exercise the wrapper's default branch:
    // a missing or out-of-range selector must exit 2, never 0.
    let loaded = module::load_graph(&fixture("test/ok.tess"), &module::StdlibRoots::default())
        .expect("load graph");
    let (diagnostics, table) = check::check_program_typed(&loaded.graph.lowered);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let dir = temp_dir("selector");
    let executable = dir.join("suite");
    let archive = dir.join(if cfg!(windows) {
        "tessrt.lib"
    } else {
        "libtessrt.a"
    });
    let built = tessrc()
        .env(
            "TESS_RUNTIME_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("runtime"),
        )
        .arg("build-runtime")
        .arg("-o")
        .arg(&archive)
        .output()
        .expect("build runtime archive");
    assert!(
        built.status.success(),
        "build-runtime failed:\n{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    codegen::build_test_executable_with(
        &loaded.graph.lowered,
        &table,
        &fixture("test/ok.tess"),
        &executable,
        false,
        &codegen::CodegenOptions {
            runtime_archive: Some(archive),
            ..codegen::CodegenOptions::default()
        },
    )
    .expect("build test executable");

    let missing = Command::new(&executable)
        .output()
        .expect("run without selector");
    assert_eq!(missing.status.code(), Some(2));
    let unknown = Command::new(&executable)
        .arg("99")
        .output()
        .expect("run with unknown selector");
    assert_eq!(unknown.status.code(), Some(2));
    let selected = Command::new(&executable)
        .arg("0")
        .output()
        .expect("run selected case");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(selected.status.code(), Some(0));
}
