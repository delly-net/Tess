//! v0.5 M22P: Windows x64 process runtime and `std::process` MIR lowering.
//!
//! Windows-only: these tests build the `tessrt.lib` COFF archive with
//! `tessc build-runtime --target x86_64-pc-windows-msvc` (which now includes
//! `process.obj`), compile Tess programs that use `std::process`, and run the
//! resulting PE32+ images. `PATH` is poisoned and `TESS_AS`/`TESS_CC` point at
//! missing files so any fallback to GNU `as` or a C compiler fails loudly.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::asm;
use tessc::obj::archive::read_coff_archive;
use tessc::obj::ObjectFormat;

fn tessc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessc"))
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
        std::env::temp_dir().join(format!("tess-m22p-{label}-{}-{stamp}", std::process::id()));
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
    let mut command = tessc();
    command
        .env("PATH", &path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", runtime);
    command
}

fn build_program(dir: &Path, source: &Path, output: &Path) -> Output {
    self_hosted_command(dir, &repo_runtime())
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(source)
        .output()
        .expect("run tessc build")
}

fn run_in(program: &Path, cwd: &Path) -> (Option<i32>, String, String) {
    let output = Command::new(program)
        .current_dir(cwd)
        .output()
        .expect("run program");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

#[test]
fn std_process_run_captures_output_and_exit_code() {
    let dir = temp_dir("run");
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::process;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let out = process::run(\"echo\", [\"hello-m22p\"])?;\n",
            "    assert(out.code == 0, \"echo exit code\");\n",
            "    assert(out.stdout.contains(\"hello-m22p\"), \"stdout captured\");\n",
            "    let bad = process::run(\"tess_missing_program_m22p\", [])?;\n",
            "    assert(bad.code != 0, \"missing program exits non-zero\");\n",
            "    assert(bad.stderr.len() > 0, \"stderr captured\");\n",
            "    print(\"run-ok\\n\");\n",
            "    return ok(());\n",
            "}\n",
        ),
    )
    .expect("write source");
    let executable = dir.join("app.exe");
    let output = build_program(&dir, &source, &executable);
    assert!(
        output.status.success(),
        "build should not need `as`/`cc`: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (code, stdout, stderr) = run_in(&executable, &work);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "run-ok\n");
}

#[test]
fn std_process_spawn_streams_stdin_and_stdout() {
    let dir = temp_dir("spawn");
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::process;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let handle = process::spawn(\"cmd\", [\"/c\", \"sort\"]);\n",
            "    assert(handle != 0, \"spawn\");\n",
            "    let written = process::write(handle, \"b\\na\\n\");\n",
            "    assert(written == 0, \"write stdin\");\n",
            "    process::close_stdin(handle);\n",
            "    var out = \"\";\n",
            "    var done = 0;\n",
            "    while (done == 0) {\n",
            "        let mask = process::poll(handle, 1000);\n",
            "        if ((mask & 2) != 0) {\n",
            "            out = out + process::read(handle, 4096);\n",
            "        }\n",
            "        if ((mask & 4) != 0) {\n",
            "            done = 1;\n",
            "        }\n",
            "    }\n",
            "    let code = process::wait(handle);\n",
            "    assert(code == 0, \"child exit code\");\n",
            "    assert(out.contains(\"a\"), \"stdout captured\");\n",
            "    print(out);\n",
            "    print(\"spawn-ok\\n\");\n",
            "    return ok(());\n",
            "}\n",
        ),
    )
    .expect("write source");
    let executable = dir.join("app.exe");
    let output = build_program(&dir, &source, &executable);
    assert!(
        output.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (code, stdout, stderr) = run_in(&executable, &work);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(stdout.ends_with("spawn-ok\n"), "stdout: {stdout}");
}

#[test]
fn std_process_build_is_deterministic() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::process;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let out = process::run(\"echo\", [\"deterministic\"])?;\n",
            "    print(out.stdout);\n",
            "    return ok(());\n",
            "}\n",
        ),
    )
    .expect("write source");
    let first = dir.join("first.exe");
    let second = dir.join("second.exe");
    for output in [&first, &second] {
        let result = build_program(&dir, &source, output);
        assert!(
            result.status.success(),
            "build failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let a = fs::read(&first).expect("read first");
    let b = fs::read(&second).expect("read second");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(a, b, "two PE builds must be byte-identical");
}

#[test]
fn runtime_archive_includes_process_and_is_deterministic() {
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
            .expect("run tessc build-runtime");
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
    assert!(
        names.contains(&"process.obj".to_string()),
        "process.obj missing: {names:?}"
    );
    for excluded in ["plugin.obj", "ffi_guard.obj", "plugin_os.obj"] {
        assert!(
            !names.contains(&excluded.to_string()),
            "{excluded} must not be part of the Windows runtime: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn platform_shims_assemble_for_their_object_formats() {
    // Pure encoding checks: the Linux shim is not executed on this host, but a
    // syntax/encoding regression would fail the build here.
    let runtime = repo_runtime();
    let linux = fs::read_to_string(runtime.join("platform/linux/shim.s")).expect("read Linux shim");
    asm::assemble(&linux, ObjectFormat::Elf64).expect("assemble Linux shim");
    let windows =
        fs::read_to_string(runtime.join("platform/windows/shim.s")).expect("read Windows shim");
    asm::assemble(&windows, ObjectFormat::CoffX64).expect("assemble Windows shim");
}
