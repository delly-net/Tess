//! M23B integration tests: the bootstrap assembly emitter, ELF64 writer and
//! Win64 COFF writer (first/second/fourth slice).
//!
//! Small Tess drivers construct/parse a program, run the bootstrap MIR
//! lowering and assembly emitter, and print `.s` text or object bytes as hex.
//! The tests build those drivers with the self-hosted link path (no
//! `as`/`cc`) and compare their output byte-for-byte with the reference
//! compiler's `--emit-asm --no-link` output (Linux System V), its ELF64
//! `--emit-obj` output, or the reference library's Win64 assembly and COFF
//! output for `x86_64-pc-windows-msvc` (the CLI only targets the host).
//!
//! The final tests lower the whole `compiler-tess` module graph to MIR with
//! the reference backend (the new modules stay within the MIR-lowerable
//! subset) and check that unsupported MIR constructs fail closed with `E4008`
//! instead of emitting partial assembly.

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

fn reference_asm(source: &Path, dir: &Path, stem: &str) -> String {
    let output = dir.join(stem);
    let result = tessrc()
        .arg("build")
        .arg("--emit-asm")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .output()
        .expect("run tessrc --emit-asm");
    assert!(
        result.status.success(),
        "reference assembly failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let asm_path = output.with_extension("s");
    fs::read_to_string(&asm_path).expect("read reference assembly")
}

/// Reference assembly for an arbitrary target through the library API. The
/// `tessrc` CLI only builds for the host, so Win64 expectations come from the
/// same frontend/lowering/backend chain the CLI uses.
fn reference_asm_for_target(source: &Path, target: &str) -> String {
    let text = fs::read_to_string(source).expect("read fixture source");
    let (outcome, table) = tessrc::check_source_typed(&text);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program = tessrc::lower::lower_program(&outcome.program, &table, target)
        .expect("reference lowering succeeds");
    tessrc::backend::x86_64::emit_program_with_source(&program, false, "fixture.tess")
        .expect("reference emission succeeds")
}

/// Reference COFF x64 bytes for an arbitrary target through the library API
/// (same frontend/lowering/backend/assembler chain the CLI uses on a Windows
/// host).
fn reference_coff_for_target(source: &Path, target: &str) -> Vec<u8> {
    let text = fs::read_to_string(source).expect("read fixture source");
    let (outcome, table) = tessrc::check_source_typed(&text);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program =
        tessrc::lower::lower_program(&outcome.program, &table, target).expect("lowering succeeds");
    let assembly =
        tessrc::backend::x86_64::emit_program_with_source(&program, false, "fixture.tess")
            .expect("reference emission succeeds");
    let object = tessrc::asm::assemble(&assembly, tessrc::obj::ObjectFormat::CoffX64)
        .expect("reference COFF assembly succeeds");
    object.write().expect("reference COFF write succeeds")
}

fn win64_hello_source() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("ok")
        .join("hello.tess")
}

fn win64_arith_source() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess")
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
        let result = tessrc()
            .arg("build")
            .arg("--emit-asm")
            .arg("--no-link")
            .arg("-o")
            .arg(&output)
            .arg(&fixture)
            .output()
            .expect("run tessrc --emit-asm");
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
        output.contains("E4008: floating-point operator `rem`"),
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
    assert!(mir.contains("tess_fn__130_asm::emit_program ("));
}

fn decode_hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .trim()
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .map(|byte| match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            other => panic!("unexpected hex digit `{}`", other as char),
        })
        .collect();
    assert!(digits.len() % 2 == 0, "odd hex length");
    digits
        .chunks(2)
        .map(|pair| (pair[0] << 4) | pair[1])
        .collect()
}

/// Reference `--emit-obj --no-link` output for a source file.
fn reference_object(source: &Path, dir: &Path, stem: &str) -> Vec<u8> {
    let output = dir.join(stem);
    let result = tessrc()
        .arg("build")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .output()
        .expect("run tessrc --emit-obj");
    assert!(
        result.status.success(),
        "reference object failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(output.with_extension("o")).expect("read reference object")
}

#[test]
fn hello_object_matches_reference() {
    let dir = temp_dir("obj-hello");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_hello.tess", &driver);
    let actual = decode_hex(&run_driver(&driver));

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("ok")
        .join("hello.tess");
    let expected = reference_object(&source, &dir, "hello");
    assert_eq!(actual.len(), expected.len(), "object length differs");
    assert_eq!(actual, expected, "ELF64 object bytes differ");
}

#[test]
fn arith_object_matches_reference() {
    let dir = temp_dir("obj-arith");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_arith.tess", &driver);
    let actual = decode_hex(&run_driver(&driver));

    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23a")
        .join("arith.tess");
    let expected = reference_object(&source, &dir, "arith");
    assert_eq!(actual.len(), expected.len(), "object length differs");
    assert_eq!(actual, expected, "ELF64 object bytes differ");
}

#[test]
fn emit_obj_is_deterministic() {
    let dir = temp_dir("obj-deterministic");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_arith.tess", &driver);
    let first = run_driver(&driver);
    let second = run_driver(&driver);
    assert_eq!(first, second, "object hex is not deterministic");
}

#[test]
fn unsupported_encoder_operand_fails_closed() {
    let dir = temp_dir("obj-unsupported");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_unsupported.tess", &driver);
    let output = run_driver(&driver);
    assert!(
        output.contains("E4020:"),
        "unexpected fail-closed output:\n{output}"
    );
    assert!(
        !output.contains("7f454c46"),
        "partial object leaked:\n{output}"
    );
}

#[test]
fn write_bytes_primitive_writes_binary() {
    let dir = temp_dir("write-bytes");
    let target = dir.join("bytes.bin");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        format!(
            "import std::fs;\n\nfn main() -> Unit {{\n    var bytes: [UInt8] = [];\n    bytes.push(0 as UInt8);\n    bytes.push(1 as UInt8);\n    bytes.push(255 as UInt8);\n    bytes.push(128 as UInt8);\n    match (fs::write_bytes(\"{}\", bytes)) {{\n        case ok(_) => {{}}\n        case err(_) => {{ eprintln(\"write failed\"); return; }}\n    }}\n    return;\n}}\n",
            target.display()
        ),
    )
    .expect("write fixture");

    let binary = dir.join("main");
    let result = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&binary)
        .arg(&source)
        .output()
        .expect("build write_bytes fixture");
    assert!(
        result.status.success(),
        "build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let run = Command::new(&binary)
        .env("PATH", "")
        .output()
        .expect("run write_bytes fixture");
    assert!(
        run.status.success(),
        "run failed:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(fs::read(&target).expect("read bytes.bin"), vec![0, 1, 255, 128]);
}

#[test]
fn win64_hello_asm_matches_reference() {
    let dir = temp_dir("win64-hello");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_win64_hello.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&win64_hello_source(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "Win64 hello assembly differs");
}

#[test]
fn win64_arith_asm_matches_reference() {
    let dir = temp_dir("win64-arith");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_win64_arith.tess", &driver);
    let actual = run_driver(&driver);
    let expected = reference_asm_for_target(&win64_arith_source(), "x86_64-pc-windows-msvc");
    assert_eq!(actual, expected, "Win64 arith assembly differs");
}

#[test]
fn win64_emit_asm_is_deterministic() {
    let dir = temp_dir("win64-deterministic");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_win64_arith.tess", &driver);
    let first = run_driver(&driver);
    let second = run_driver(&driver);
    assert_eq!(first, second, "Win64 assembly is not deterministic");
}

#[test]
fn win64_bad_target_fails_closed() {
    let dir = temp_dir("win64-bad-target");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_win64_bad_target.tess", &driver);
    let actual = run_driver(&driver);

    let text = fs::read_to_string(win64_hello_source()).expect("read fixture source");
    let (outcome, table) = tessrc::check_source_typed(&text);
    assert!(outcome.diagnostics.is_empty());
    let program = tessrc::lower::lower_program(&outcome.program, &table, "x86_64-pc-windows-gnu")
        .expect("lowering succeeds");
    let message =
        tessrc::backend::x86_64::emit_program(&program, false).expect_err("target rejected");
    assert_eq!(actual, format!("error: {message}\n"));
    assert!(!actual.contains(".text"), "partial assembly leaked:\n{actual}");
}

#[test]
fn win64_hello_object_matches_reference() {
    let dir = temp_dir("win64-obj-hello");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_win64_hello.tess", &driver);
    let actual = decode_hex(&run_driver(&driver));
    let expected = reference_coff_for_target(&win64_hello_source(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual.len(),
        expected.len(),
        "Win64 COFF hello object length differs"
    );
    assert_eq!(actual, expected, "Win64 COFF hello object bytes differ");
}

#[test]
fn win64_arith_object_matches_reference() {
    let dir = temp_dir("win64-obj-arith");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_win64_arith.tess", &driver);
    let actual = decode_hex(&run_driver(&driver));
    let expected = reference_coff_for_target(&win64_arith_source(), "x86_64-pc-windows-msvc");
    assert_eq!(
        actual.len(),
        expected.len(),
        "Win64 COFF arith object length differs"
    );
    assert_eq!(actual, expected, "Win64 COFF arith object bytes differ");
}

#[test]
fn win64_emit_obj_is_deterministic() {
    let dir = temp_dir("win64-obj-deterministic");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_win64_arith.tess", &driver);
    let first = run_driver(&driver);
    let second = run_driver(&driver);
    assert_eq!(first, second, "Win64 COFF object hex is not deterministic");
}

#[test]
fn win64_unsupported_object_fails_closed() {
    let dir = temp_dir("win64-obj-unsupported");
    let driver = dir.join("selfcheck");
    build_driver("m23b_selfcheck_obj_win64_unsupported.tess", &driver);
    let output = run_driver(&driver);
    assert!(
        output.contains("E4020:"),
        "unexpected fail-closed output:\n{output}"
    );
    assert!(
        !output.contains("6486"),
        "partial COFF object leaked:\n{output}"
    );
}
