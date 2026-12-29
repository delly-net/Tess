//! v0.6.23 integration tests: `[build] copy` file list.
//!
//! `tess.toml` `[build] copy = [{ from = "...", to = "..." }]` copies files
//! from the manifest directory into the build output directory after a
//! successful build, on every stage (`build`, `run`, `--lib`, standalone and
//! dynamic plugin library builds).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "support/memguard.rs"]
mod memguard;

fn temp_base(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v0623-copy-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp base");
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
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

/// Minimal host project: `tess.toml`, `assets/data.txt`, `host/src/main.tess`.
fn host_project(label: &str, copy_line: &str) -> PathBuf {
    let base = temp_base(label);
    let project = base.join("project");
    fs::create_dir_all(project.join("assets")).expect("create assets");
    fs::create_dir_all(project.join("host").join("src")).expect("create src");
    fs::write(project.join("assets").join("data.txt"), "asset-data\n").expect("write asset");
    fs::write(
        project.join("host").join("src").join("main.tess"),
        "fn main() -> Unit {\n    print(\"ok\");\n}\n",
    )
    .expect("write main");
    let manifest = format!(
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\n{copy_line}\n"
    );
    fs::write(project.join("tess.toml"), manifest).expect("write manifest");
    project
}

#[test]
fn build_copies_manifest_files_to_output_dir() {
    if !native_backend_available() {
        return;
    }
    let project = host_project(
        "build",
        "copy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]",
    );
    let build = tessrc(&project, &["build", "--manifest", "tess.toml", "host/src/main.tess"]);
    assert!(build.status.success(), "build failed: {}", text(&build));
    let copied = project.join("host").join("src").join("data").join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "asset-data\n"
    );
    let stdout = String::from_utf8_lossy(&build.stdout);
    assert!(
        stdout.contains("copied assets/data.txt -> data/data.txt"),
        "expected copy line in output: {stdout}"
    );
}

#[test]
fn run_copies_manifest_files_to_manifest_dir() {
    if !native_backend_available() {
        return;
    }
    let project = host_project(
        "run",
        "copy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]",
    );
    let run = tessrc(&project, &["run", "--manifest", "tess.toml", "host/src/main.tess"]);
    assert!(run.status.success(), "run failed: {}", text(&run));
    let run_stdout = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
    assert!(
        run_stdout.contains("copied assets/data.txt -> data/data.txt"),
        "expected copy line in run output: {run_stdout}"
    );
    assert!(
        run_stdout.ends_with("ok"),
        "expected program output after copy line: {run_stdout}"
    );
    let copied = project.join("data").join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "asset-data\n"
    );
}

#[test]
fn build_lib_copies_to_package_output_dir() {
    if !native_backend_available() {
        return;
    }
    let base = temp_base("lib");
    let project = base.join("project");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("cdylib")
            .join("math"),
        &project,
    );
    fs::create_dir_all(project.join("assets")).expect("create assets");
    fs::write(project.join("assets").join("data.txt"), "lib-data\n").expect("write asset");
    let mut manifest = fs::read_to_string(project.join("tess.toml")).expect("read manifest");
    manifest.push_str(
        "\n[build]\ncopy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]\n",
    );
    fs::write(project.join("tess.toml"), manifest).expect("write manifest");
    let build = tessrc(&project, &["build", "--lib"]);
    assert!(build.status.success(), "lib build failed: {}", text(&build));
    let copied = project
        .join("dist")
        .join("math")
        .join("data")
        .join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "lib-data\n"
    );
}

#[test]
fn standalone_plugin_build_copies_to_output_dir() {
    if !native_backend_available() {
        return;
    }
    let base = temp_base("plugin");
    let project = base.join("project");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("plugins")
            .join("dyn"),
        &project,
    );
    fs::create_dir_all(project.join("assets")).expect("create assets");
    fs::write(project.join("assets").join("data.txt"), "plugin-data\n").expect("write asset");
    let manifest = fs::read_to_string(project.join("tess.toml")).expect("read manifest");
    let manifest = manifest.replace(
        "plugin-mode = \"dynamic\"",
        "plugin-mode = \"dynamic\"\ncopy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]",
    );
    fs::write(project.join("tess.toml"), manifest).expect("write manifest");
    let build = tessrc(
        &project,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(
        build.status.success(),
        "standalone plugin build failed: {}",
        text(&build)
    );
    let copied = project
        .join("math")
        .join("src")
        .join("data")
        .join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "plugin-data\n"
    );
}

#[test]
fn invalid_copy_manifest_diagnostics() {
    for (label, line, code) in [
        (
            "unknown-key",
            "copy = [{ from = \"assets/data.txt\", to = \"b.txt\", extra = \"x\" }]",
            "E9004",
        ),
        ("not-an-array", "copy = \"assets/data.txt\"", "E9007"),
        (
            "non-table-entry",
            "copy = [\"assets/data.txt\"]",
            "E9007",
        ),
        ("missing-to", "copy = [{ from = \"assets/data.txt\" }]", "E9007"),
        (
            "empty-from",
            "copy = [{ from = \"\", to = \"b.txt\" }]",
            "E9007",
        ),
        (
            "absolute-from",
            "copy = [{ from = \"/abs/a.txt\", to = \"b.txt\" }]",
            "E9007",
        ),
        (
            "escaping-to",
            "copy = [{ from = \"assets/data.txt\", to = \"../b.txt\" }]",
            "E9007",
        ),
        (
            "non-string-to",
            "copy = [{ from = \"assets/data.txt\", to = 1 }]",
            "E9007",
        ),
    ] {
        let project = host_project(label, line);
        let build = tessrc(
            &project,
            &["build", "--manifest", "tess.toml", "host/src/main.tess"],
        );
        assert!(
            !build.status.success(),
            "{label}: invalid copy manifest must fail: {}",
            text(&build)
        );
        assert!(
            text(&build).contains(code),
            "{label}: expected {code}: {}",
            text(&build)
        );
    }
}

#[test]
fn missing_copy_source_fails_without_artifact() {
    if !native_backend_available() {
        return;
    }
    let project = host_project(
        "missing",
        "copy = [{ from = \"assets/missing.txt\", to = \"data/data.txt\" }]",
    );
    let build = tessrc(
        &project,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert_eq!(
        build.status.code(),
        Some(2),
        "missing copy source must exit 2: {}",
        text(&build)
    );
    assert!(
        text(&build).contains("E9007"),
        "expected E9007: {}",
        text(&build)
    );
    assert!(
        !exe(&project, "main").exists(),
        "no executable may be produced when a copy source is missing"
    );
}

fn runtime_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("runtime")
}

fn runtime_archive() -> PathBuf {
    let triple = tessrc::target::TargetSpec::host_triple();
    runtime_dir()
        .join("prebuilt")
        .join(triple)
        .join(if cfg!(windows) { "tessrt.lib" } else { "libtessrt.a" })
}

fn bootstrap_compiler(skip: &mut bool) -> Option<&'static Path> {
    static BUILT: OnceLock<Option<PathBuf>> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let cap = memguard::budget_for(1536, "v06_copy_manifest bootstrap")?;
        let dir = std::env::temp_dir().join(format!(
            "tess-v0623-copy-boot-{}",
            std::process::id()
        ));
        let output = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
        let entry = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("compiler-tess")
            .join("src")
            .join("90_main.tess");
        let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
        command.arg("build").arg("-o").arg(&output).arg(&entry);
        command.env("TESS_RUNTIME_DIR", runtime_dir());
        command.env("TESS_RUNTIME_ARCHIVE", runtime_archive());
        let result = memguard::output_limited(&mut command, cap).expect("run tessrc build");
        assert!(
            result.status.success(),
            "bootstrap build failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        Some(output)
    });
    if built.is_none() {
        *skip = true;
    }
    built.as_deref()
}

#[test]
fn bootstrap_build_copies_manifest_files() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_build_copies_manifest_files: memory budget");
        return;
    };
    let project = host_project(
        "bootstrap",
        "copy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]",
    );
    let build = Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&project)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap build");
    assert!(
        build.status.success(),
        "bootstrap build failed: {}",
        text(&build)
    );
    let copied = project.join("host").join("src").join("data").join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "asset-data\n"
    );
    let run = run_exe(&exe(&project, "main"), &project);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "ok"
    );
}

#[test]
fn bootstrap_run_copies_manifest_files() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_run_copies_manifest_files: memory budget");
        return;
    };
    let project = host_project(
        "bootstrap-run",
        "copy = [{ from = \"assets/data.txt\", to = \"data/data.txt\" }]",
    );
    let run = Command::new(compiler)
        .args(["run", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&project)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap run");
    assert!(run.status.success(), "bootstrap run failed: {}", text(&run));
    let stdout = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
    assert!(
        stdout.contains("copied assets/data.txt -> data/data.txt"),
        "expected copy line in bootstrap run output: {stdout}"
    );
    let copied = project.join("data").join("data.txt");
    assert_eq!(
        fs::read_to_string(&copied).expect("read copied file"),
        "asset-data\n"
    );
}

#[test]
fn bootstrap_rejects_missing_copy_source() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_rejects_missing_copy_source: memory budget");
        return;
    };
    let project = host_project(
        "bootstrap-missing",
        "copy = [{ from = \"assets/missing.txt\", to = \"data/data.txt\" }]",
    );
    let build = Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&project)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap build");
    assert_eq!(
        build.status.code(),
        Some(2),
        "bootstrap missing copy source must exit 2: {}",
        text(&build)
    );
    assert!(
        text(&build).contains("E9007"),
        "expected E9007: {}",
        text(&build)
    );
    assert!(
        !exe(&project, "main").exists(),
        "no executable may be produced when a copy source is missing"
    );
}
