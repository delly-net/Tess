//! M23B integration tests: the bootstrap assembly emitter (first slice).
//!
//! Two small Tess drivers construct/parse a program, run the bootstrap MIR
//! lowering and assembly emitter, and print `.s` text. The tests build those
//! drivers with the self-hosted link path (no `as`/`cc`) and compare their
//! output byte-for-byte with the reference compiler's
//! `--emit-asm --no-link` output.
//!
//! The final tests lower the whole `compiler-tess` module graph to MIR with
//! the reference backend (the new modules stay within the MIR-lowerable
//! subset) and check that unsupported MIR instructions fail closed with
//! `E4008` instead of emitting partial assembly.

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
        "tess-m23b-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessc() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessc"));
    // The self-hosted assembly/link path must not need external tools.
    command.env("PATH", "");
    command
}

fn build_driver(driver: &str, output: &Path) {
    let path = repo_root()
        .join("compiler-tess")
        .join("tests")
        .join(driver);
    let result = tessc()
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(&path)
        .output()
        .expect("run tessc build");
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

fn reference_asm(source: &Path, dir: &Path, stem: &str) -> String {
    let output = dir.join(stem);
    let result = tessc()
        .arg("build")
        .arg("--emit-asm")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .output()
        .expect("run tessc --emit-asm");
    assert!(
        result.status.success(),
        "reference assembly failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let asm_path = output.with_extension("s");
    fs::read_to_string(&asm_path).expect("read reference assembly")
}

#[test]
fn hello_asm_matches_reference() {
    let dir = temp_dir("hello");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_hello.tess", &driver);
    let actual = run_driver(&driver);

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("ok")
        .join("hello.tess");
    let expected = reference_asm(&source, &dir, "hello");
    assert_eq!(actual, expected);
}

#[test]
fn arith_and_control_flow_asm_matches_reference() {
    let dir = temp_dir("arith");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_arith.tess", &driver);
    let actual = run_driver(&driver);

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess");
    let expected = reference_asm(&source, &dir, "arith");
    assert_eq!(actual, expected);
}

#[test]
fn emit_asm_is_deterministic() {
    let dir = temp_dir("deterministic");
    let fixture = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess");

    for stem in ["first", "second"] {
        let output = dir.join(stem);
        let result = tessc()
            .arg("build")
            .arg("--emit-asm")
            .arg("--no-link")
            .arg("-o")
            .arg(&output)
            .arg(&fixture)
            .output()
            .expect("run tessc --emit-asm");
        assert!(
            result.status.success(),
            "emit-asm failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let first = fs::read(dir.join("first.s")).expect("first assembly");
    let second = fs::read(dir.join("second.s")).expect("second assembly");
    assert_eq!(first, second);
}

#[test]
fn unsupported_instruction_fails_closed() {
    let dir = temp_dir("unsupported");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_unsupported.tess", &driver);
    let output = run_driver(&driver);
    assert!(
        output.contains("E4008: instruction `memset v0, v1, v2`"),
        "unexpected fail-closed output:\n{output}"
    );
    assert!(!output.contains(".text"), "partial assembly leaked:\n{output}");
}

#[test]
fn bootstrap_sources_lower_to_mir() {
    let dir = temp_dir("bootstrap");
    let output = dir.join("bootstrap");
    let entry = repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess");
    let result = tessc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&entry)
        .output()
        .expect("run tessc --emit-mir on the bootstrap");
    assert!(
        result.status.success(),
        "bootstrap MIR lowering failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let mir = fs::read_to_string(output.with_extension("mir")).expect("read bootstrap MIR");
    assert!(mir.starts_with(".mir mir-v1\n.target x86_64-unknown-linux-gnu\n"));
    assert!(mir.contains("tess_fn__130_asm::emit_program ("));
}
