//! v0.5 M22A end-to-end tests for the self-hosted ELF64 linker.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::link::{link, LinkOptions};

fn tessc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessc"))
}

fn tess_link() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tess-link"))
}

fn runtime_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-link-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_ok(command: &mut Command) {
    let output = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run command");
    assert!(
        output.status.success(),
        "command failed: {:?}\nstdout: {}\nstderr: {}",
        command,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn links_and_runs_a_static_executable_without_cc() {
    let dir = temp_dir("e2e");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn add(a: Int, b: Int) -> Int {\n    return a + b;\n}\n\nfn main() -> Unit {\n    var x: Int = add(20, 22);\n    while (x > 0) {\n        x = x - 1;\n    }\n    return;\n}\n",
    )
    .expect("write source");

    let object = dir.join("main.o");
    run_ok(
        tessc()
            .current_dir(&dir)
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&object)
            .arg("main.tess"),
    );

    let archive = dir.join("libtessrt.a");
    run_ok(
        tessc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let executable = dir.join("program");
    run_ok(
        tessc()
            .arg("link")
            .arg("-o")
            .arg(&executable)
            .arg(&object)
            .arg(&archive),
    );

    let status = Command::new(&executable)
        .status()
        .expect("run linked executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn link_output_is_deterministic_and_both_entry_points_agree() {
    let dir = temp_dir("determinism");
    let source = dir.join("main.tess");
    fs::write(&source, "fn main() -> Unit {\n    return;\n}\n").expect("write source");
    let object = dir.join("main.o");
    run_ok(
        tessc()
            .current_dir(&dir)
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&object)
            .arg("main.tess"),
    );
    let archive = dir.join("libtessrt.a");
    run_ok(
        tessc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let first = dir.join("first");
    let second = dir.join("second");
    let third = dir.join("third");
    run_ok(
        tessc()
            .arg("link")
            .arg("-o")
            .arg(&first)
            .arg(&object)
            .arg(&archive),
    );
    run_ok(
        tessc()
            .arg("link")
            .arg("-o")
            .arg(&second)
            .arg(&object)
            .arg(&archive),
    );
    run_ok(tess_link().arg("-o").arg(&third).arg(&object).arg(&archive));

    let first_bytes = fs::read(&first).expect("read first");
    assert_eq!(first_bytes, fs::read(&second).expect("read second"));
    assert_eq!(first_bytes, fs::read(&third).expect("read third"));
}

#[test]
fn print_map_lists_the_entry_symbol() {
    let dir = temp_dir("map");
    let source = dir.join("main.tess");
    fs::write(&source, "fn main() -> Unit {\n    return;\n}\n").expect("write source");
    let object = dir.join("main.o");
    run_ok(
        tessc()
            .current_dir(&dir)
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&object)
            .arg("main.tess"),
    );
    let archive = dir.join("libtessrt.a");
    run_ok(
        tessc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let output = tessc()
        .arg("link")
        .arg("--print-map")
        .arg("-o")
        .arg(dir.join("program"))
        .arg(&object)
        .arg(&archive)
        .output()
        .expect("run link");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("entry _start"), "{stdout}");
    assert!(stdout.contains(" _start\n"), "{stdout}");
}

fn write_object(dir: &Path, name: &str, source: &str) -> PathBuf {
    let object = tessc::asm::assemble(source, tessc::obj::ObjectFormat::Elf64)
        .expect("assemble test object");
    let bytes = object.write().expect("encode test object");
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write test object");
    path
}

#[test]
fn rejects_undefined_symbols() {
    let dir = temp_dir("undefined");
    let object = write_object(
        &dir,
        "calls_missing.o",
        ".text\n.globl _start\n.type _start, @function\n_start:\n\tcall missing\n\tret\n",
    );
    let output = link(&LinkOptions {
        inputs: vec![object],
        output: dir.join("program"),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
    })
    .expect_err("undefined symbol must fail");
    assert!(output.contains("undefined symbol"), "{output}");
    assert!(output.contains("missing"), "{output}");
}

#[test]
fn rejects_duplicate_strong_symbols() {
    let dir = temp_dir("duplicate");
    let source = ".text\n.globl dup\n.type dup, @function\ndup:\n\tret\n";
    let first = write_object(&dir, "first.o", source);
    let second = write_object(&dir, "second.o", source);
    let output = link(&LinkOptions {
        inputs: vec![first, second],
        output: dir.join("program"),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: Some("dup".to_string()),
        print_map: false,
    })
    .expect_err("duplicate symbol must fail");
    assert!(output.contains("duplicate symbol"), "{output}");
    assert!(output.contains("dup"), "{output}");
}

#[test]
fn rejects_non_linux_targets_with_e4020() {
    let dir = temp_dir("target");
    let output = link(&LinkOptions {
        inputs: vec![dir.join("unused.o")],
        output: dir.join("program"),
        target: "x86_64-pc-windows-msvc".to_string(),
        entry: None,
        print_map: false,
    })
    .expect_err("windows target must fail");
    assert!(output.starts_with("E4020"), "{output}");
}
