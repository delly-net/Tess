//! v0.5 M22A end-to-end tests for the self-hosted ELF64 linker.
//!
//! These tests target `x86_64-unknown-linux-gnu` explicitly and run ELF
//! binaries, so they are compiled on Linux x86-64 hosts only.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::link::{link, LinkOptions};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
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
        tessrc()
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
        tessrc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let executable = dir.join("program");
    run_ok(
        tessrc()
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
        tessrc()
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
        tessrc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let first = dir.join("first");
    let second = dir.join("second");
    let third = dir.join("third");
    run_ok(
        tessrc()
            .arg("link")
            .arg("-o")
            .arg(&first)
            .arg(&object)
            .arg(&archive),
    );
    run_ok(
        tessrc()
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
        tessrc()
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
        tessrc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let output = tessrc()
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
    let object = tessrc::asm::assemble(source, tessrc::obj::ObjectFormat::Elf64)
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
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect_err("undefined symbol must fail");
    assert!(output.contains("undefined symbol"), "{output}");
    assert!(output.contains("missing"), "{output}");
}

#[test]
fn links_libc_import_dynamically_and_runs() {
    let dir = temp_dir("dynamic-import");
    let object = write_object(
        &dir,
        "dlerror.o",
        ".text\n.globl _start\n.type _start, @function\n_start:\n\tcall dlerror\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\n",
    );
    let executable = dir.join("program");
    let summary = link(&LinkOptions {
        inputs: vec![object],
        output: executable.clone(),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("dynamic link");
    assert_eq!(summary.dynamic_imports, vec!["dlerror".to_string()]);
    assert!(
        summary.map_text().contains("imports dlerror\n"),
        "{}",
        summary.map_text()
    );

    let status = Command::new(&executable)
        .status()
        .expect("run dynamically linked executable");
    assert_eq!(status.code(), Some(0));

    let bytes = fs::read(&executable).expect("read executable");
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("/lib64/ld-linux-x86-64.so.2"),
        "dynamic executable is missing PT_INTERP path"
    );
    assert!(text.contains("libc.so.6"), "missing DT_NEEDED name");
}

#[test]
fn links_dlopen_and_calls_into_libc() {
    let dir = temp_dir("dlopen");
    let source = ".text\n.globl _start\n.type _start, @function\n_start:\n\tleaq path(%rip), %rdi\n\tmovl $2, %esi\n\tcall dlopen\n\ttestq %rax, %rax\n\tje fail\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\nfail:\n\tmovl $1, %edi\n\tmovl $231, %eax\n\tsyscall\n.data\npath:\n\t.byte 108, 105, 98, 99, 46, 115, 111, 46, 54, 0\n";
    let object = write_object(&dir, "dlopen.o", source);
    let executable = dir.join("program");
    let summary = link(&LinkOptions {
        inputs: vec![object],
        output: executable.clone(),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("dynamic link");
    assert_eq!(summary.dynamic_imports, vec!["dlopen".to_string()]);

    let status = Command::new(&executable)
        .status()
        .expect("run dlopen executable");
    assert_eq!(status.code(), Some(0), "dlopen returned NULL");
}

#[test]
fn dynamic_link_output_is_deterministic() {
    let dir = temp_dir("dynamic-determinism");
    let object = write_object(
        &dir,
        "dlerror.o",
        ".text\n.globl _start\n.type _start, @function\n_start:\n\tcall dlerror\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\n",
    );
    let first = dir.join("first");
    let second = dir.join("second");
    for output in [&first, &second] {
        link(&LinkOptions {
            inputs: vec![object.clone()],
            output: output.clone(),
            target: "x86_64-unknown-linux-gnu".to_string(),
            entry: None,
            print_map: false,
            shared: false,
            exports: Vec::new(),
        
            allow_imports: Vec::new(),})
        .expect("dynamic link");
    }
    assert_eq!(
        fs::read(&first).expect("read first"),
        fs::read(&second).expect("read second")
    );
}

#[test]
fn links_runtime_plugin_os_dynamically() {
    let dir = temp_dir("dynamic-plugin");
    // v0.5 M24: build the plugin shared object with the self-hosted path
    // instead of compiling C with the system compiler.
    let plugin_source = dir.join("plug.tess");
    fs::write(
        &plugin_source,
        "pub fn plugin_add(a: Int, b: Int) -> Int {\n    return a + b;\n}\n\nfn main() -> Unit {\n    return;\n}\n",
    )
    .expect("write plugin source");
    let plugin_object = dir.join("plug.o");
    run_ok(
        tessrc()
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&plugin_object)
            .arg(&plugin_source),
    );
    let archive = dir.join("libtessrt.a");
    run_ok(
        tessrc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    // v0.5 M24 fourth slice: every Tess object references the panic state
    // area maintained by the platform shim, so the shared plugin must link
    // the runtime archive just like a normal executable does.
    let plugin = dir.join("libplug.so");
    run_ok(
        tessrc()
            .arg("link")
            .arg("--shared")
            .arg("-o")
            .arg(&plugin)
            .arg(&plugin_object)
            .arg(&archive),
    );

    let path_hex = plugin
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let assembly = format!(
        ".text\n.globl _start\n.type _start, @function\n_start:\n\tleaq plugin_path(%rip), %rdi\n\tcall tess_rt_plugin_os_open\n\ttestq %rax, %rax\n\tje fail\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\nfail:\n\tmovl $1, %edi\n\tmovl $231, %eax\n\tsyscall\n.data\nplugin_path:\n\t.byte {path_hex}, 0\n"
    );
    let object = write_object(&dir, "load_plugin.o", &assembly);
    let executable = dir.join("program");
    let summary = link(&LinkOptions {
        inputs: vec![object, archive],
        output: executable.clone(),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("dynamic plugin link");
    assert_eq!(
        summary.dynamic_imports,
        vec![
            "dlerror".to_string(),
            "dlopen".to_string(),
            "dlsym".to_string()
        ]
    );

    let status = Command::new(&executable)
        .status()
        .expect("run plugin loader");
    assert_eq!(status.code(), Some(0), "dlopen of runtime plugin failed");
}

#[test]
fn static_program_has_no_interp() {
    let dir = temp_dir("static-no-interp");
    let object = write_object(
        &dir,
        "static.o",
        ".text\n.globl _start\n.type _start, @function\n_start:\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\n",
    );
    let executable = dir.join("program");
    let summary = link(&LinkOptions {
        inputs: vec![object],
        output: executable.clone(),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("static link");
    assert!(summary.dynamic_imports.is_empty());
    let bytes = fs::read(&executable).expect("read executable");
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("/lib64/ld-linux-x86-64.so.2"));
    assert!(!text.contains("libc.so.6"));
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
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect_err("duplicate symbol must fail");
    assert!(output.contains("duplicate symbol"), "{output}");
    assert!(output.contains("dup"), "{output}");
}

#[test]
fn rejects_unsupported_targets_with_e4020() {
    // Windows PE is supported since M22J (see `tests/m22j.rs`/`m22k.rs`); the
    // ELF path still rejects targets outside its host triple.
    let dir = temp_dir("target");
    let output = link(&LinkOptions {
        inputs: vec![dir.join("unused.o")],
        output: dir.join("program"),
        target: "aarch64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect_err("unsupported target must fail");
    assert!(output.starts_with("E4020"), "{output}");
}
