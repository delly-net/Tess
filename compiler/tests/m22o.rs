//! v0.5 M22O: Windows x64 filesystem runtime.
//!
//! Windows-only: these tests build the `tessrt.lib` COFF archive with
//! `tessrc build-runtime --target x86_64-pc-windows-msvc`, compile Tess programs
//! that use `std::fs`, and run the resulting PE32+ images. `PATH` is poisoned
//! and `TESS_AS`/`TESS_CC` point at missing files so any fallback to GNU `as`
//! or a C compiler fails loudly.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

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
        std::env::temp_dir().join(format!("tess-m22o-{label}-{}-{stamp}", std::process::id()));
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

fn build_program(dir: &Path, source: &Path, output: &Path) -> Output {
    self_hosted_command(dir, &repo_runtime())
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(source)
        .output()
        .expect("run tessrc build")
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
fn std_fs_roundtrip_runs_without_as_or_cc() {
    let dir = temp_dir("roundtrip");
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::fs;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let path = \"tess_m22o.txt\";\n",
            "    fs::write_text(path, \"hello-fs\")?;\n",
            "    let text = fs::read_text(path)?;\n",
            "    print(text + \"\\n\");\n",
            "    assert(fs::exists(path), \"exists file\");\n",
            "    assert(fs::exists(\".\"), \"exists dir\");\n",
            "    assert(fs::is_dir(\".\"), \"is_dir dir\");\n",
            "    assert(!fs::is_dir(path), \"file is not dir\");\n",
            "    fs::copy(path, \"tess_m22o_copy.txt\")?;\n",
            "    let entries = fs::list_dir(\".\")?;\n",
            "    assert(entries.contains(\"tess_m22o.txt\"), \"list file\");\n",
            "    assert(entries.contains(\"tess_m22o_copy.txt\"), \"list copy\");\n",
            "    fs::remove(path)?;\n",
            "    fs::remove(\"tess_m22o_copy.txt\")?;\n",
            "    assert(!fs::exists(path), \"removed\");\n",
            "    print(\"fs-ok\\n\");\n",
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
    assert_eq!(stdout, "hello-fs\nfs-ok\n");
}

#[test]
fn std_fs_list_dir_sorts_and_removes_empty_directory() {
    let dir = temp_dir("list");
    let work = dir.join("work");
    let listdir = work.join("listdir");
    fs::create_dir_all(&listdir).expect("create list dir");
    fs::create_dir_all(work.join("emptydir")).expect("create empty dir");
    fs::write(listdir.join("b.txt"), "B").expect("write b");
    fs::write(listdir.join("a.txt"), "A").expect("write a");
    fs::write(listdir.join(".hidden"), "H").expect("write hidden");

    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::fs;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let entries = fs::list_dir(\"listdir\")?;\n",
            "    assert(entries.len() == 2, \"two visible entries\");\n",
            "    assert(entries[0] == \"a.txt\", \"first sorted\");\n",
            "    assert(entries[1] == \"b.txt\", \"second sorted\");\n",
            "    fs::remove(\"emptydir\")?;\n",
            "    assert(!fs::exists(\"emptydir\"), \"emptydir removed\");\n",
            "    print(\"list-ok\\n\");\n",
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
    assert_eq!(stdout, "list-ok\n");
}

#[test]
fn std_fs_errors_report_runtime_message() {
    let dir = temp_dir("error");
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::fs;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let text = fs::read_text(\"missing-file.txt\")?;\n",
            "    print(text);\n",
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

    let (code, _stdout, stderr) = run_in(&executable, &work);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("open `missing-file.txt` failed: No such file or directory"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn std_fs_mkdir_creates_single_directory_and_reports_errors() {
    let dir = temp_dir("mkdir");
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::fs;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    fs::mkdir(\"newdir\")?;\n",
            "    assert(fs::is_dir(\"newdir\"), \"newdir created\");\n",
            "    var existing = \"\";\n",
            "    match (fs::mkdir(\"newdir\")) {\n",
            "        case ok(_) => {}\n",
            "        case err(error) => { existing = error.message; }\n",
            "    }\n",
            "    assert(existing.len() > 0, \"existing dir reports an error\");\n",
            "    var missing = \"\";\n",
            "    match (fs::mkdir(\"newdir/missing/child\")) {\n",
            "        case ok(_) => {}\n",
            "        case err(error) => { missing = error.message; }\n",
            "    }\n",
            "    assert(missing.contains(\"No such file or directory\"), \"missing parent reports ENOENT\");\n",
            "    fs::mkdir(\"newdir/child\")?;\n",
            "    assert(fs::is_dir(\"newdir/child\"), \"child created\");\n",
            "    fs::remove(\"newdir/child\")?;\n",
            "    fs::remove(\"newdir\")?;\n",
            "    print(\"mkdir-ok\\n\");\n",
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
    assert_eq!(stdout, "mkdir-ok\n");
}

#[test]
fn std_fs_build_is_deterministic() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(
        &source,
        concat!(
            "import std::fs;\n",
            "\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    fs::write_text(\"tess_m22o.txt\", \"deterministic\")?;\n",
            "    let text = fs::read_text(\"tess_m22o.txt\")?;\n",
            "    print(text + \"\\n\");\n",
            "    fs::remove(\"tess_m22o.txt\")?;\n",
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
