//! v0.5 M22M: Windows x64 run chain (Win64 backend + Windows runtime).
//!
//! These tests are Windows-only: they build the `tessrt.lib` COFF archive with
//! `tessrc build-runtime --target x86_64-pc-windows-msvc`, compile minimal Tess
//! programs with the self-hosted assembler and `tess-link` PE path, and run the
//! resulting PE32+ images. `PATH` is poisoned and `TESS_AS`/`TESS_CC` point at
//! missing files so any fallback to GNU `as` or a C compiler fails loudly.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::archive::read_coff_archive;
use tessrc::obj::{ObjectFile, ObjectFormat};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn repo_runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22m-{label}-{}-{stamp}", std::process::id()));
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

fn run_program(path: &Path) -> (Option<i32>, String, String) {
    let output = Command::new(path).output().expect("run program");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("u16"))
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("u32"))
}

/// Read the PE32+ machine/magic/entry fields produced by `tess-link`.
fn pe_header(path: &Path) -> (u16, u16, u32) {
    let bytes = fs::read(path).expect("read PE");
    assert_eq!(&bytes[0..2], b"MZ", "missing DOS header");
    let e_lfanew = read_u32(&bytes, 0x3c) as usize;
    assert_eq!(
        &bytes[e_lfanew..e_lfanew + 4],
        b"PE\0\0",
        "missing PE signature"
    );
    let machine = read_u16(&bytes, e_lfanew + 4);
    let optional = e_lfanew + 24;
    let magic = read_u16(&bytes, optional);
    let entry = read_u32(&bytes, optional + 16);
    (machine, magic, entry)
}

#[test]
fn build_runtime_produces_a_deterministic_coff_archive() {
    let dir = temp_dir("runtime");
    let first = dir.join("first.lib");
    let second = dir.join("second.lib");
    for output in [&first, &second] {
        let result = self_hosted_command(&dir, &repo_runtime())
            .arg("build-runtime")
            .arg("--target")
            .arg("x86_64-pc-windows-msvc")
            .arg("-o")
            .arg(output)
            .output()
            .expect("run tessrc build-runtime");
        assert!(
            result.status.success(),
            "build-runtime failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let a = fs::read(&first).expect("read first archive");
    let b = fs::read(&second).expect("read second archive");
    assert_eq!(a, b, "runtime archives must be byte-identical");

    let members = read_coff_archive(&a).expect("parse COFF archive");
    let names: Vec<String> = members.iter().map(|member| member.name.clone()).collect();
    for expected in [
        "array.obj",
        "cli.obj",
        "ffi.obj",
        "ffi_guard.obj",
        "format.obj",
        "fs.obj",
        "io.obj",
        "map.obj",
        "mem.obj",
        "panic.obj",
        "path.obj",
        "plugin.obj",
        "plugin_os.obj",
        "process.obj",
        "shim.obj",
        "start.obj",
        "string.obj",
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected}: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_and_run_minimal_program_without_as_or_cc() {
    let dir = temp_dir("build");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "struct Point {\n",
            "    x: Int,\n",
            "    y: Int,\n",
            "}\n",
            "fn fib(n: Int) -> Int {\n",
            "    if (n < 2) {\n",
            "        return n;\n",
            "    }\n",
            "    return fib(n - 1) + fib(n - 2);\n",
            "}\n",
            "fn main() -> Unit {\n",
            "    let text = \"alpha,beta,gamma\";\n",
            "    let parts = text.split(\",\");\n",
            "    print(parts[1] + \"\\n\");\n",
            "    let chars = \"hé\".chars();\n",
            "    print(chars[1].to_string() + \"\\n\");\n",
            "    var values: [Int] = [1, 2];\n",
            "    values.push(3);\n",
            "    print(values[2].to_string() + \"\\n\");\n",
            "    let p = Point { x: 3, y: 4 };\n",
            "    print((p.x * p.y).to_string() + \"\\n\");\n",
            "    print(fib(10).to_string() + \"\\n\");\n",
            "    eprintln(\"warn\");\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");

    let first = dir.join("first.exe");
    let second = dir.join("second.exe");
    for output in [&first, &second] {
        let result = self_hosted_command(&dir, &repo_runtime())
            .arg("build")
            .arg("-o")
            .arg(output)
            .arg(&source)
            .output()
            .expect("run tessrc build");
        assert!(
            result.status.success(),
            "build should not need `as`/`cc`: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let a = fs::read(&first).expect("read first PE");
    let b = fs::read(&second).expect("read second PE");
    assert_eq!(a, b, "two PE builds must be byte-identical");

    let (machine, magic, entry) = pe_header(&first);
    assert_eq!(machine, 0x8664, "PE machine must be x86-64");
    assert_eq!(magic, 0x20b, "PE optional header must be PE32+");
    assert_ne!(entry, 0, "entry point must be set");

    let (code, stdout, stderr) = run_program(&first);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "beta\né\n3\n12\n55\n");
    assert_eq!(stderr, "warn\n");
}

#[test]
fn default_test_runs_without_as_or_cc() {
    let dir = temp_dir("test");
    let source = dir.join("suite.tess");
    fs::write(
        &source,
        concat!(
            "fn add(a: Int, b: Int) -> Int {\n",
            "    return a + b;\n",
            "}\n",
            "test \"adds\" {\n",
            "    assert(add(1, 2) == 3, \"add\");\n",
            "}\n",
            "test \"negates\" {\n",
            "    assert(add(-1, 1) == 0, \"negate\");\n",
            "}\n",
        ),
    )
    .expect("write suite");

    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("test")
        .arg(&source)
        .output()
        .expect("run tessrc test");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "test failed: {stderr}");
    assert!(stdout.starts_with("TAP version 13\n1..2\n"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("ok 2 - negates"), "{stdout}");

    fs::write(
        &source,
        concat!(
            "fn add(a: Int, b: Int) -> Int {\n",
            "    return a + b;\n",
            "}\n",
            "test \"adds\" {\n",
            "    assert(add(1, 2) == 3, \"add\");\n",
            "}\n",
            "test \"fails\" {\n",
            "    assert(add(1, 2) == 4, \"bad add\");\n",
            "}\n",
            "test \"again\" {\n",
            "    assert(add(1, 1) == 2, \"again\");\n",
            "}\n",
        ),
    )
    .expect("rewrite suite");
    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("test")
        .arg(&source)
        .output()
        .expect("run tessrc test");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("not ok 2 - fails"), "{stdout}");
    assert!(stdout.contains("ok 3 - again"), "{stdout}");
}

#[test]
fn panic_reports_and_exits_one() {
    let dir = temp_dir("panic");
    let source = dir.join("boom.tess");
    fs::write(
        &source,
        concat!(
            "fn divide(a: Int, b: Int) -> Int {\n",
            "    return a / b;\n",
            "}\n",
            "fn main() -> Unit {\n",
            "    let value: Int = divide(1, 0);\n",
            "    print(value.to_string());\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");

    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("run")
        .arg(&source)
        .output()
        .expect("run tessrc run");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("panic[R1003]"), "stderr: {stderr}");
    assert!(stderr.contains("division by zero"), "stderr: {stderr}");

    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("run")
        .arg("--json-errors")
        .arg(&source)
        .output()
        .expect("run tessrc run --json-errors");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("{\"code\":\"R1003\""),
        "JSON panic record expected: {stderr}"
    );
}

#[test]
fn emit_object_is_a_deterministic_coff_object() {
    let dir = temp_dir("object");
    let first = dir.join("first");
    let second = dir.join("second");
    for output in [&first, &second] {
        let result = self_hosted_command(&dir, &repo_runtime())
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(output)
            .arg(fixture("run/ok/hello.tess"))
            .output()
            .expect("run tessrc build --emit-obj");
        assert!(
            result.status.success(),
            "emit-obj failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let a = fs::read(first.with_extension("obj")).expect("read first object");
    let b = fs::read(second.with_extension("obj")).expect("read second object");
    assert_eq!(a, b, "objects must be byte-identical");
    let object = ObjectFile::parse(&a).expect("parse object");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(object.format, ObjectFormat::CoffX64);
}

#[test]
fn windows_boundaries_fail_closed() {
    let dir = temp_dir("boundaries");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    print(\"ok\\n\");\n    return;\n}\n",
    )
    .expect("write source");

    // M22T: PE debug information is now produced (see `tests/m22t.rs`).

    // v0.6.4: cross-OS runtime builds are supported (stage A+B), so a Windows
    // host builds the Linux GNU archive; unknown targets still fail closed.
    let cross_runtime = dir.join("linux.a");
    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("build-runtime")
        .arg("--target")
        .arg("x86_64-unknown-linux-gnu")
        .arg("-o")
        .arg(&cross_runtime)
        .output()
        .expect("run cross build-runtime");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "cross build-runtime failed: {stderr}"
    );
    let archive = fs::read(&cross_runtime).expect("read cross runtime archive");
    assert!(archive.starts_with(b"!<arch>\n"), "expected GNU archive");
    assert!(
        tessrc::obj::archive::read_archive(&archive)
            .expect("parse GNU archive")
            .iter()
            .any(|member| member.name == "start.o"),
        "cross runtime archive must contain start.o"
    );
    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("build-runtime")
        .arg("--target")
        .arg("aarch64-apple-darwin")
        .arg("-o")
        .arg(dir.join("unknown.a"))
        .output()
        .expect("run unknown target build-runtime");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("E4020"), "stderr: {stderr}");

    // M22Q: Windows cdylibs are no longer a closed boundary.
    let lib_dir = dir.join("lib");
    fs::create_dir_all(lib_dir.join("src")).expect("create lib dir");
    fs::write(
        lib_dir.join("tess.toml"),
        concat!(
            "[package]\n",
            "name = \"wlib\"\n",
            "version = \"0.3.0\"\n",
            "[lib]\n",
            "kind = \"cdylib\"\n",
            "root = \"src/lib.tess\"\n",
            "abi = \"c\"\n",
            "abi-version = 1\n",
            "[lib.exports]\n",
            "add = {}\n",
        ),
    )
    .expect("write manifest");
    fs::write(
        lib_dir.join("src").join("lib.tess"),
        "pub fn add(a: Int, b: Int) -> Int {\n    return a + b;\n}\n",
    )
    .expect("write lib source");
    let output = self_hosted_command(&dir, &repo_runtime())
        .arg("build")
        .arg("--lib")
        .arg("--manifest")
        .arg(lib_dir.join("tess.toml"))
        .arg("-o")
        .arg(dir.join("dist"))
        .arg(lib_dir.join("src").join("lib.tess"))
        .output()
        .expect("run tessrc build --lib");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "Windows cdylib build failed: {stderr}"
    );
    let dll = dir.join("dist").join("wlib").join("wlib.dll");
    assert!(
        dll.is_file(),
        "Windows cdylib was not produced: {}",
        dll.display()
    );
    let bytes = fs::read(&dll).expect("read DLL");
    assert_eq!(&bytes[..2], b"MZ", "Windows cdylib must be a PE image");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn runtime_archive_is_built_on_demand() {
    let dir = temp_dir("on-demand");
    let runtime = dir.join("runtime");
    copy_tree(&repo_runtime(), &runtime);
    fs::remove_dir_all(runtime.join("prebuilt")).ok();

    let source = dir.join("app.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    print(\"ok\\n\");\n    return;\n}\n",
    )
    .expect("write source");
    let executable = dir.join("app.exe");

    let output = self_hosted_command(&dir, &runtime)
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "build failed: {stderr}");

    let archive = runtime
        .join("prebuilt")
        .join("x86_64-pc-windows-msvc")
        .join("tessrt.lib");
    assert!(archive.is_file(), "Windows runtime archive was not built");

    let (code, stdout, stderr) = run_program(&executable);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "ok\n");
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target dir");
    for entry in fs::read_dir(source).expect("read source dir") {
        let entry = entry.expect("read dir entry");
        let from = entry.path();
        let to = target.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy file");
        }
    }
}
