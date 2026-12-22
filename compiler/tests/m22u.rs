//! v0.5 M22U: Windows x64 console output path (`WriteConsoleW`).
//!
//! These tests are Windows-only. They build the `tessrt.lib` COFF archive with
//! `tessrc build-runtime --target x86_64-pc-windows-msvc`, exercise
//! `tess_console_encode` from a hand-written COFF object linked by the
//! self-hosted PE linker, and check that redirected stdout/stderr keep their
//! original UTF-8 bytes. `PATH` is poisoned and `TESS_AS`/`TESS_CC` point at
//! missing files so any fallback to GNU `as` or a C compiler fails loudly.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::asm;
use tessrc::link::{self, LinkOptions};
use tessrc::obj::ObjectFormat;

const TARGET: &str = "x86_64-pc-windows-msvc";

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn repo_runtime() -> PathBuf {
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
        std::env::temp_dir().join(format!("tess-m22u-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// An empty directory used as `PATH`; no external tool can be found there.
fn empty_path(dir: &Path) -> PathBuf {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    path
}

fn self_hosted_command(dir: &Path, runtime: &Path) -> Command {
    let path = empty_path(dir);
    let mut command = tessrc();
    command
        .env("PATH", &path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", runtime);
    command
}

fn run_program(path: &Path) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    let output = Command::new(path).output().expect("run program");
    (output.status.code(), output.stdout, output.stderr)
}

fn build_runtime(dir: &Path) -> Vec<u8> {
    let output = dir.join("tessrt.lib");
    let result = self_hosted_command(dir, &repo_runtime())
        .arg("build-runtime")
        .arg("--target")
        .arg(TARGET)
        .arg("-o")
        .arg(&output)
        .output()
        .expect("run tessrc build-runtime");
    assert!(
        result.status.success(),
        "build-runtime failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(&output).expect("read runtime archive")
}

#[test]
fn kernel32_imports_list_console_apis() {
    let file = fs::read_to_string(repo_runtime().join("platform/windows/kernel32.imports"))
        .expect("read kernel32 imports");
    let listed: Vec<&str> = file
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert!(listed.contains(&"GetConsoleMode"), "{listed:?}");
    assert!(listed.contains(&"WriteConsoleW"), "{listed:?}");
    let mut sorted = listed.clone();
    sorted.sort_unstable();
    assert_eq!(listed, sorted, "import allowlist must stay sorted");
}

#[test]
fn shim_implements_console_write_path() {
    let shim =
        fs::read_to_string(repo_runtime().join("platform/windows/shim.s")).expect("read shim");
    for marker in [
        "GetConsoleMode",
        "WriteConsoleW",
        "tess_console_encode",
        "tess_console_release",
        "tess_console_write",
        ".globl tess_console_encode",
    ] {
        assert!(shim.contains(marker), "shim is missing `{marker}`");
    }
    // `tess_rt_write` probes the standard handles with GetConsoleMode.
    let write_at = shim.find("tess_rt_write:").expect("tess_rt_write label");
    let tail = &shim[write_at..];
    assert!(
        tail.contains("GetConsoleMode"),
        "tess_rt_write must probe the console"
    );
    assert!(
        tail.contains("call tess_console_write"),
        "tess_rt_write must use the console path"
    );
}

#[test]
fn console_encode_produces_utf16_units() {
    let dir = temp_dir("encode");
    let archive = build_runtime(&dir);

    // `Aé中😀` is 10 UTF-8 bytes -> 5 UTF-16 units (the last is a surrogate
    // pair). `A<0xFF>B` exercises the invalid-sequence replacement path.
    let source = r#"
.text
.globl _start
.type _start, @function
_start:
	subq $40, %rsp
	leaq sample_mixed(%rip), %rcx
	movq $10, %rdx
	leaq units_mixed(%rip), %r8
	call tess_console_encode
	testq %rax, %rax
	je .Lfail
	movq %rax, %rbx
	movq units_mixed(%rip), %r9
	cmpq $5, %r9
	jne .Lfail
	movzwq 0(%rbx), %rax
	cmpq $65, %rax
	jne .Lfail
	movzwq 2(%rbx), %rax
	cmpq $233, %rax
	jne .Lfail
	movzwq 4(%rbx), %rax
	cmpq $20013, %rax
	jne .Lfail
	movzwq 6(%rbx), %rax
	cmpq $55357, %rax
	jne .Lfail
	movzwq 8(%rbx), %rax
	cmpq $56832, %rax
	jne .Lfail
	movq %rbx, %rcx
	call tess_console_release
	leaq sample_invalid(%rip), %rcx
	movq $3, %rdx
	leaq units_invalid(%rip), %r8
	call tess_console_encode
	testq %rax, %rax
	je .Lfail
	movq %rax, %rbx
	movq units_invalid(%rip), %r9
	cmpq $3, %r9
	jne .Lfail
	movzwq 0(%rbx), %rax
	cmpq $65, %rax
	jne .Lfail
	movzwq 2(%rbx), %rax
	cmpq $65533, %rax
	jne .Lfail
	movzwq 4(%rbx), %rax
	cmpq $66, %rax
	jne .Lfail
	movq %rbx, %rcx
	call tess_console_release
	movl $0, %ecx
	call ExitProcess
.Lfail:
	movl $1, %ecx
	call ExitProcess
.data
sample_mixed:
	.byte 0x41, 0xC3, 0xA9, 0xE4, 0xB8, 0xAD, 0xF0, 0x9F, 0x98, 0x80
sample_invalid:
	.byte 0x41, 0xFF, 0x42
units_mixed:
	.quad 0
units_invalid:
	.quad 0
"#;
    let object = asm::assemble(source, ObjectFormat::CoffX64)
        .expect("assemble console encode probe")
        .write()
        .expect("write COFF object");
    let object_path = dir.join("probe.obj");
    fs::write(&object_path, &object).expect("write object");
    let archive_path = dir.join("tessrt.lib");
    fs::write(&archive_path, &archive).expect("write archive");
    let exe = dir.join("probe.exe");
    link::link(&LinkOptions {
        inputs: vec![object_path, archive_path],
        output: exe.clone(),
        target: TARGET.to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("link console encode probe");

    let (code, stdout, stderr) = run_program(&exe);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        code,
        Some(0),
        "probe failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
}

#[test]
fn console_program_keeps_piped_utf8_bytes() {
    let dir = temp_dir("piped");
    let source = dir.join("unicode.tess");
    fs::write(
        &source,
        concat!(
            "fn main() -> Unit {\n",
            "    print(\"中文😀\\n\");\n",
            "    eprintln(\"错误:é\");\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");

    let exe = dir.join("unicode.exe");
    let result = self_hosted_command(&dir, &repo_runtime())
        .arg("build")
        .arg("-o")
        .arg(&exe)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    assert!(
        result.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // Redirected handles keep the raw UTF-8 byte path.
    let (code, stdout, stderr) = run_program(&exe);
    assert_eq!(
        code,
        Some(0),
        "stderr: {:?}",
        String::from_utf8_lossy(&stderr)
    );
    assert_eq!(stdout, "中文😀\n".as_bytes());
    assert_eq!(stderr, "错误:é\n".as_bytes());

    // The console branch is compiled into the image: the import table names
    // both kernel32 entry points.
    let image = fs::read(&exe).expect("read PE");
    assert!(image.windows(14).any(|window| window == b"GetConsoleMode"));
    assert!(image.windows(13).any(|window| window == b"WriteConsoleW"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn json_panic_message_keeps_utf8_bytes() {
    let dir = temp_dir("panic");
    let source = dir.join("boom.tess");
    fs::write(
        &source,
        concat!(
            "fn main() -> Unit {\n",
            "    panic(\"中文错误😀\");\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");

    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("run")
        .arg("--json-errors")
        .arg(&source)
        .output()
        .expect("run tessrc run --json-errors");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("\"message\":\"中文错误😀\""),
        "expected exact UTF-8 panic message: {stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}
