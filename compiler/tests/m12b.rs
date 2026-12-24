//! M12B integration tests: source plugins and the dynamic/static build modes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn temp_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m12b-{label}-{}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(&fixture(), &dir);
    dir
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target");
    for entry in fs::read_dir(source).expect("read dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy file");
        }
    }
}

fn set_mode(dir: &Path, mode: &str) {
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace(
            "plugin-mode = \"dynamic\"",
            &format!("plugin-mode = \"{mode}\""),
        );
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
}

fn tessrc(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run tessrc")
}

fn run_exe(path: &Path, dir: &Path) -> Output {
    Command::new(path)
        .current_dir(dir)
        .output()
        .expect("run exe")
}

fn exe(dir: &Path, stem: &str) -> PathBuf {
    dir.join("host")
        .join("src")
        .join(format!("{stem}{}", std::env::consts::EXE_SUFFIX))
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

/// v0.5 M24: the self-hosted MIR backend supports x86-64 Linux and Windows.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

#[test]
fn dual_modes_produce_the_same_output() {
    if !native_backend_available() {
        return;
    }
    let dynamic = temp_project("dual-dyn");
    let build = tessrc(
        &dynamic,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(build.status.success(), "dynamic build failed");
    let dynamic_run = run_exe(&exe(&dynamic, "main"), &dynamic);

    let stat = temp_project("dual-static");
    set_mode(&stat, "static");
    let build = tessrc(
        &stat,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "static build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let static_run = run_exe(&exe(&stat, "main"), &stat);

    assert_eq!(text(&dynamic_run), text(&static_run));
    assert_eq!(dynamic_run.status.code(), static_run.status.code());
    let stdout = String::from_utf8_lossy(&build.stdout);
    assert!(stdout.contains("bundled math fnv1a64:"), "stdout: {stdout}");
}

#[test]
fn static_has_no_plugin_library_dependency() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static-no-lib");
    set_mode(&dir, "static");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(build.status.success(), "static build failed");
    assert!(!dir.join("dist").exists(), "static must not produce dist/");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n");
}

#[test]
fn static_panic_reports_r1104() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static-panic");
    set_mode(&dir, "static");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/panic.tess"],
    );
    assert!(build.status.success(), "static build failed");
    let run = run_exe(&exe(&dir, "panic"), &dir);
    assert_eq!(text(&run), "caught code=1104\n");
}

#[test]
fn dynamic_missing_library_after_build_reports_r1101() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("delete-dll");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "dynamic build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "ok\n");
    let ext = if cfg!(windows) { "dll" } else { "so" };
    let _ = fs::remove_file(
        dir.join("host")
            .join("src")
            .join(format!("math.0.3.0.{ext}")),
    );
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1101\n");
}

#[test]
fn static_requires_source_e9007() {
    let dir = temp_project("e9007");
    set_mode(&dir, "static");
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace("source = \"math/src/math.tess\"\n", "");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let output = tessrc(
        &dir,
        &["check", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("E9007"), "expected E9007: {combined}");
}

#[test]
fn static_emit_asm_writes_one_file() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static-asm");
    set_mode(&dir, "static");
    let build = tessrc(
        &dir,
        &[
            "build",
            "--manifest",
            "tess.toml",
            "--emit-asm",
            "host/src/main.tess",
        ],
    );
    assert!(build.status.success(), "static build failed");
    assert!(dir.join("host/src/main.s").exists(), "host assembly missing");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n");
}
