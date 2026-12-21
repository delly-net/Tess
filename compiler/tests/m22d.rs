//! v0.5 M22D: default `build`/`run`/`test` use the self-hosted linker.
//!
//! These tests poison `PATH`, `TESS_AS` and `TESS_CC` so any accidental
//! fallback to GNU `as` or a system C compiler fails loudly instead of
//! silently using the transitional path.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
        std::env::temp_dir().join(format!("tess-m22d-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// An empty directory used as `PATH`; no external tool can be found there.
fn empty_path(dir: &Path) -> PathBuf {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    path
}

fn self_hosted_command(path: &Path) -> Command {
    let mut command = tessrc();
    command
        .env("PATH", path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", repo_runtime());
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

#[test]
fn default_build_and_run_use_the_self_hosted_linker() {
    let dir = temp_dir("build");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "fn main() -> Unit {\n",
            "    let text = \"alpha,beta,gamma\";\n",
            "    let parts = text.split(\",\");\n",
            "    print(parts[1] + \"\\n\");\n",
            "    let chars = \"hé\".chars();\n",
            "    print(chars[1].to_string() + \"\\n\");\n",
            "    var values: [Int] = [1, 2];\n",
            "    values.push(3);\n",
            "    print(values[2].to_string() + \"\\n\");\n",
            "    eprintln(\"warn\");\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");

    let executable = dir.join("app");
    let output = self_hosted_command(&empty_path(&dir))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "build should not need `as`/`cc`: {stderr}"
    );

    let bytes = fs::read(&executable).expect("read executable");
    assert!(
        !bytes
            .windows(b"/lib64/ld-linux-x86-64.so.2".len())
            .any(|window| window == b"/lib64/ld-linux-x86-64.so.2"),
        "pure programs must stay static (no PT_INTERP)"
    );

    let (code, stdout, stderr) = run_program(&executable);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "beta\né\n3\n");
    assert_eq!(stderr, "warn\n");
}

#[test]
fn default_test_runs_without_cc_or_as() {
    let dir = temp_dir("test");
    let path = empty_path(&dir);

    let output = self_hosted_command(&path)
        .arg("test")
        .arg(fixture("test/ok.tess"))
        .output()
        .expect("run tessrc test");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "test failed: {stderr}");
    assert!(stdout.starts_with("TAP version 13\n1..2\n"), "{stdout}");
    assert!(stdout.contains("ok 1 - adds"), "{stdout}");
    assert!(stdout.contains("ok 2 - negates"), "{stdout}");

    let output = self_hosted_command(&path)
        .arg("test")
        .arg(fixture("test/fail.tess"))
        .output()
        .expect("run tessrc test");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout.contains("not ok 2 - fails"), "{stdout}");
    assert!(stdout.contains("ok 3 - again"), "{stdout}");
}

#[test]
fn default_build_is_deterministic() {
    let dir = temp_dir("determinism");
    let first = dir.join("a");
    let second = dir.join("b");
    let path = empty_path(&dir);
    for output in [&first, &second] {
        let result = self_hosted_command(&path)
            .arg("build")
            .arg("-o")
            .arg(output)
            .arg(fixture("ok/hello.tess"))
            .output()
            .expect("run tessrc build");
        assert!(
            result.status.success(),
            "build failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let a = fs::read(&first).expect("read first");
    let b = fs::read(&second).expect("read second");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(a, b, "two builds must be byte-identical");
}

#[test]
fn runtime_archive_is_built_on_demand() {
    let dir = temp_dir("runtime");
    let runtime = dir.join("runtime");
    copy_tree(&repo_runtime(), &runtime);
    fs::remove_dir_all(runtime.join("prebuilt")).ok();

    let source = dir.join("app.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    print(\"ok\\n\");\n    return;\n}\n",
    )
    .expect("write source");
    let executable = dir.join("app");

    let mut command = tessrc();
    command
        .env("PATH", empty_path(&dir))
        .env("TESS_AS", dir.join("missing-as"))
        .env("TESS_CC", dir.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", &runtime);
    let output = command
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "build failed: {stderr}");

    let (triple, archive_name) = if cfg!(windows) {
        ("x86_64-pc-windows-msvc", "tessrt.lib")
    } else {
        ("x86_64-unknown-linux-gnu", "libtessrt.a")
    };
    let archive = runtime
        .join("prebuilt")
        .join(triple)
        .join(archive_name);
    assert!(archive.is_file(), "runtime archive was not built on demand");

    let (code, stdout, _) = run_program(&executable);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(0));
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
