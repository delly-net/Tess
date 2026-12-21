//! M23A integration tests: the bootstrap MIR mirror.
//!
//! Two small Tess drivers construct/parse a program, run the bootstrap
//! lowering and print `.mir` text. The tests build those drivers with the
//! self-hosted link path (no `as`/`cc`) and compare their output byte-for-byte
//! with the reference compiler's `--emit-mir --no-link` output.
//!
//! The final test lowers the whole `compiler-tess` module graph to MIR with
//! the reference backend. It proves the new `100_mir.tess`/`110_lower.tess`
//! sources stay within the MIR-lowerable language subset (the bootstrap
//! executable itself still awaits M23C std/module symbol lowering).

#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-m23a-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessrc() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    // The self-hosted assembly/link path must not need external tools.
    command.env("PATH", "");
    command
}

fn build_driver(driver: &str, output: &Path) {
    let path = repo_root()
        .join("compiler-tess")
        .join("tests")
        .join(driver);
    let result = tessrc()
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(&path)
        .output()
        .expect("run tessrc build");
    assert!(
        result.status.success(),
        "driver build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn run_driver(driver: &Path) -> String {
    let output = Command::new(driver).output().expect("run driver");
    assert!(
        output.status.success(),
        "driver failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 stdout")
}

fn reference_mir(source: &Path, dir: &Path, stem: &str) -> String {
    let output = dir.join(stem);
    let result = tessrc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .output()
        .expect("run tessrc --emit-mir");
    assert!(
        result.status.success(),
        "reference MIR failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let mir_path = output.with_extension("mir");
    fs::read_to_string(&mir_path).expect("read reference MIR")
}

#[test]
fn hello_mir_matches_reference() {
    let dir = temp_dir("hello");
    let driver = dir.join("selfcheck");
    build_driver("m23a_selfcheck.tess", &driver);
    let actual = run_driver(&driver);

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("ok")
        .join("hello.tess");
    let expected = reference_mir(&source, &dir, "hello");
    assert_eq!(actual, expected);
}

#[test]
fn arith_and_control_flow_mir_matches_reference() {
    let dir = temp_dir("arith");
    let driver = dir.join("selfcheck_expr");
    build_driver("m23a_selfcheck_expr.tess", &driver);
    let actual = run_driver(&driver);

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess");
    let expected = reference_mir(&source, &dir, "arith");
    assert_eq!(actual, expected);
}

#[test]
fn emit_mir_is_deterministic() {
    let dir = temp_dir("deterministic");
    let fixture = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess");

    for stem in ["first", "second"] {
        let output = dir.join(stem);
        let result = tessrc()
            .arg("build")
            .arg("--emit-mir")
            .arg("--no-link")
            .arg("-o")
            .arg(&output)
            .arg(&fixture)
            .output()
            .expect("run tessrc --emit-mir");
        assert!(
            result.status.success(),
            "emit-mir failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let first = fs::read(dir.join("first.mir")).expect("first MIR");
    let second = fs::read(dir.join("second.mir")).expect("second MIR");
    assert_eq!(first, second);
}

#[test]
fn bootstrap_sources_lower_to_mir() {
    let dir = temp_dir("bootstrap");
    let output = dir.join("bootstrap");
    let entry = repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess");
    let result = tessrc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&entry)
        .output()
        .expect("run tessrc --emit-mir on the bootstrap");
    assert!(
        result.status.success(),
        "bootstrap MIR lowering failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let mir = fs::read_to_string(output.with_extension("mir")).expect("read bootstrap MIR");
    assert!(mir.starts_with(".mir mir-v1\n.target x86_64-unknown-linux-gnu\n"));
    assert!(mir.contains("tess_fn_main ("));
}
