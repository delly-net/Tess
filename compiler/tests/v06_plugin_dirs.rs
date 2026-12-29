//! v0.6.21 integration tests: `[build] plugin-dirs` external plugin
//! directories.
//!
//! Plugin `source` / `abi` / `tlb` declarations are resolved file by file:
//! each file is looked up in `plugin-dirs` in order first, and only when no
//! external directory contains it does resolution fall back to the project
//! manifest directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "support/memguard.rs"]
mod memguard;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn temp_base(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v0621-plugin-dirs-{label}-{}-{stamp}",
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
    .replace("\r\n", "\n")
}

fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

/// Create a base directory with `project/` (host only), `extA/` and `extB/`
/// holding external copies of the `math` plugin with distinct `add` bodies.
fn external_layout(label: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let base = temp_base(label);
    let project = base.join("project");
    copy_dir(&fixture(), &project);
    // Remove the in-project plugin files so only external directories provide
    // them.
    let _ = fs::remove_dir_all(project.join("math"));
    let _ = fs::remove_file(project.join("math.tessabi.json"));

    let ext_a = base.join("extA");
    let ext_b = base.join("extB");
    for (ext, bump) in [(&ext_a, 100), (&ext_b, 200)] {
        copy_dir(&fixture().join("math"), &ext.join("math"));
        fs::copy(
            fixture().join("math.tessabi.json"),
            ext.join("math.tessabi.json"),
        )
        .expect("copy contract");
        let source_path = ext.join("math").join("src").join("math.tess");
        let source = fs::read_to_string(&source_path).expect("read plugin source");
        let patched = source.replace(
            "return a + b;",
            &format!("return a + b + {bump};"),
        );
        assert_ne!(patched, source, "fixture add body must be patched");
        fs::write(&source_path, patched).expect("write plugin source");
    }
    (base, project, ext_a, ext_b)
}

fn write_manifest(project: &Path, plugin_dirs_line: &str) {
    let manifest = format!(
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n{plugin_dirs_line}\n\n[plugins.math]\nabi = \"math.tessabi.json\"\nsource = \"math/src/math.tess\"\n"
    );
    fs::write(project.join("tess.toml"), manifest).expect("write manifest");
}

fn build_and_run(project: &Path) -> String {
    let build = tessrc(
        project,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "plugin build failed: {}",
        text(&build)
    );
    let run = run_exe(&exe(project, "main"), project);
    String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n")
}

/// v0.6.22: manifest with `[package] plugins_dir` plus an optional
/// `[plugins.math]` declaration.
fn write_package_plugins_dir_manifest(
    project: &Path,
    plugins_dir_line: &str,
    build_extra: &str,
    plugin_body: &str,
) {
    let manifest = format!(
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n{plugins_dir_line}\n\n[build]\nplugin-mode = \"dynamic\"\n{build_extra}\n\n{plugin_body}"
    );
    fs::write(project.join("tess.toml"), manifest).expect("write manifest");
}

fn source_plugin_body() -> &'static str {
    "[plugins.math]\nabi = \"math.tessabi.json\"\nsource = \"math/src/math.tess\"\n"
}

fn build_and_run_with_home(project: &Path, home: &Path) -> String {
    let build = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(project)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .expect("run tessrc");
    assert!(
        build.status.success(),
        "plugin build failed: {}",
        text(&build)
    );
    let run = run_exe(&exe(project, "main"), project);
    String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n")
}

/// Copy the fixture `math` plugin (source + contract) into `dest` with its
/// `add` body patched to add `bump`.
fn copy_patched_math(dest: &Path, bump: i64) {
    copy_dir(&fixture().join("math"), &dest.join("math"));
    fs::copy(
        fixture().join("math.tessabi.json"),
        dest.join("math.tessabi.json"),
    )
    .expect("copy contract");
    let source_path = dest.join("math").join("src").join("math.tess");
    let source = fs::read_to_string(&source_path).expect("read plugin source");
    let patched = source.replace("return a + b;", &format!("return a + b + {bump};"));
    assert_ne!(patched, source, "fixture add body must be patched");
    fs::write(&source_path, patched).expect("write plugin source");
}

#[test]
fn plugin_dirs_searched_in_order_before_project() {
    if !native_backend_available() {
        return;
    }
    let (_base, project, _ext_a, _ext_b) = external_layout("order");
    write_manifest(&project, "plugin-dirs = [\"../extA\", \"../extB\"]");
    assert_eq!(build_and_run(&project), "103\nHello, 4!\n7\n");

    // Reorder the list: the second directory now wins.
    write_manifest(&project, "plugin-dirs = [\"../extB\", \"../extA\"]");
    assert_eq!(build_and_run(&project), "203\nHello, 4!\n7\n");
}

#[test]
fn plugin_dirs_fall_back_to_project_directory() {
    if !native_backend_available() {
        return;
    }
    let base = temp_base("fallback");
    let project = base.join("project");
    copy_dir(&fixture(), &project);
    let empty_ext = base.join("empty");
    fs::create_dir_all(&empty_ext).expect("create empty ext");
    write_manifest(&project, "plugin-dirs = [\"../empty\"]");
    assert_eq!(build_and_run(&project), "3\nHello, 4!\n7\n");
}

#[test]
fn plugin_dirs_resolve_each_file_independently() {
    if !native_backend_available() {
        return;
    }
    let (_base, project, ext_a, _ext_b) = external_layout("per-file");
    // Only the source lives in the external directory; the contract stays in
    // the project directory.
    fs::copy(
        fixture().join("math.tessabi.json"),
        project.join("math.tessabi.json"),
    )
    .expect("copy contract to project");
    fs::remove_file(ext_a.join("math.tessabi.json")).expect("remove external contract");
    write_manifest(&project, "plugin-dirs = [\"../extA\"]");
    assert_eq!(build_and_run(&project), "103\nHello, 4!\n7\n");
}

#[test]
fn plugin_dirs_accept_absolute_paths() {
    if !native_backend_available() {
        return;
    }
    let (_base, project, ext_a, _ext_b) = external_layout("absolute");
    let absolute = ext_a.to_string_lossy().replace('\\', "/");
    write_manifest(&project, &format!("plugin-dirs = [\"{absolute}\"]"));
    assert_eq!(build_and_run(&project), "103\nHello, 4!\n7\n");
}

#[test]
fn invalid_plugin_dirs_are_rejected() {
    let (_base, project, _ext_a, _ext_b) = external_layout("invalid");
    for (label, line) in [
        ("empty-entry", "plugin-dirs = [\"\"]"),
        ("non-string-entry", "plugin-dirs = [1]"),
        ("not-an-array", "plugin-dirs = \"../extA\""),
    ] {
        write_manifest(&project, line);
        let build = tessrc(
            &project,
            &[
                "build",
                "--manifest",
                "tess.toml",
                "host/src/main.tess",
            ],
        );
        assert!(
            !build.status.success(),
            "{label}: invalid plugin-dirs must fail: {}",
            text(&build)
        );
        assert!(
            text(&build).contains("E9007"),
            "{label}: expected E9007: {}",
            text(&build)
        );
    }
}

#[test]
fn package_plugins_dir_expands_tilde_and_precedes_project() {
    if !native_backend_available() {
        return;
    }
    let base = temp_base("pkg-tilde");
    let project = base.join("project");
    copy_dir(&fixture(), &project);
    let home = base.join("home");
    copy_patched_math(&home.join("plugins"), 100);
    write_package_plugins_dir_manifest(&project, "plugins_dir = \"~/plugins\"", "", source_plugin_body());
    assert_eq!(
        build_and_run_with_home(&project, &home),
        "103\nHello, 4!\n7\n",
        "`~/plugins` must resolve against the home directory and win over the project copy"
    );
}

#[test]
fn package_plugins_dir_resolves_tlb_with_tilde() {
    if !native_backend_available() {
        return;
    }
    let base = temp_base("pkg-tlb");
    let project = base.join("project");
    copy_dir(&fixture(), &project);
    // Build the dependency `.tlb` and install it under `~/plugins/<name>/<version>/`.
    let build = tessrc(
        &project,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(
        build.status.success(),
        "standalone math tlb build failed: {}",
        text(&build)
    );
    let home = base.join("home");
    let tlb_dest = home
        .join(".tailor")
        .join("plugins")
        .join("math")
        .join("0.3.0")
        .join("math.0.3.0.tlb");
    fs::create_dir_all(tlb_dest.parent().expect("tlb parent")).expect("create tlb dir");
    fs::copy(project.join("math/src/math.tlb"), &tlb_dest).expect("copy tlb");
    let _ = fs::remove_file(project.join("math/src/math.tlb"));
    let _ = fs::remove_dir_all(project.join("math"));
    let _ = fs::remove_file(project.join("math.tessabi.json"));
    write_package_plugins_dir_manifest(
        &project,
        "plugins_dir = \"~/.tailor/plugins\"",
        "",
        "[plugins.math]\ntlb = \"math/0.3.0/math.0.3.0.tlb\"\n",
    );
    assert_eq!(
        build_and_run_with_home(&project, &home),
        "3\nHello, 4!\n7\n",
        "`tlb` declared via `[package] plugins_dir` must resolve under `~/.tailor/plugins`"
    );
}

#[test]
fn plugin_dirs_take_precedence_over_package_plugins_dir() {
    if !native_backend_available() {
        return;
    }
    let (base, project, _ext_a, _ext_b) = external_layout("pkg-order");
    let home = base.join("home");
    let plugins_root = home.join("plugins");
    copy_patched_math(&plugins_root, 50);
    write_package_plugins_dir_manifest(
        &project,
        "plugins_dir = \"~/plugins\"",
        "plugin-dirs = [\"../extB\"]",
        source_plugin_body(),
    );
    assert_eq!(
        build_and_run_with_home(&project, &home),
        "203\nHello, 4!\n7\n",
        "`[build] plugin-dirs` must be searched before `[package] plugins_dir`"
    );
    write_package_plugins_dir_manifest(
        &project,
        "plugins_dir = \"~/plugins\"",
        "",
        source_plugin_body(),
    );
    assert_eq!(
        build_and_run_with_home(&project, &home),
        "53\nHello, 4!\n7\n",
        "`[package] plugins_dir` must win over the project-directory fallback"
    );
}

#[test]
fn invalid_package_plugins_dir_is_rejected() {
    let (_base, project, _ext_a, _ext_b) = external_layout("pkg-invalid");
    for (label, line) in [
        ("empty", "plugins_dir = \"\""),
        ("non-string", "plugins_dir = 1"),
        ("array", "plugins_dir = [\"../extA\"]"),
    ] {
        write_package_plugins_dir_manifest(&project, line, "", source_plugin_body());
        let build = tessrc(
            &project,
            &["build", "--manifest", "tess.toml", "host/src/main.tess"],
        );
        assert!(
            !build.status.success(),
            "{label}: invalid plugins_dir must fail: {}",
            text(&build)
        );
        assert!(
            text(&build).contains("E9007"),
            "{label}: expected E9007: {}",
            text(&build)
        );
    }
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
        let cap = memguard::budget_for(1536, "v06_plugin_dirs bootstrap")?;
        let dir = std::env::temp_dir().join(format!(
            "tess-v0621-plugin-dirs-boot-{}",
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
fn bootstrap_resolves_plugin_dirs_in_order() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_resolves_plugin_dirs_in_order: memory budget");
        return;
    };
    let (_base, project, _ext_a, _ext_b) = external_layout("bootstrap");
    write_manifest(&project, "plugin-dirs = [\"../extB\", \"../extA\"]");
    let build = Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&project)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap plugin build");
    assert!(
        build.status.success(),
        "bootstrap plugin build failed: {}",
        text(&build)
    );
    let run = run_exe(&exe(&project, "main"), &project);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "203\nHello, 4!\n7\n",
        "bootstrap plugin run failed: {}",
        text(&run)
    );
}

#[test]
fn bootstrap_resolves_package_plugins_dir_with_tilde() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_resolves_package_plugins_dir_with_tilde: memory budget");
        return;
    };
    let (base, project, _ext_a, _ext_b) = external_layout("boot-pkg");
    let home = base.join("home");
    copy_patched_math(&home.join("plugins"), 77);
    write_package_plugins_dir_manifest(
        &project,
        "plugins_dir = \"~/plugins\"",
        "",
        source_plugin_body(),
    );
    let build = Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&project)
        .env("PATH", "")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap plugin build");
    assert!(
        build.status.success(),
        "bootstrap plugin build failed: {}",
        text(&build)
    );
    let run = run_exe(&exe(&project, "main"), &project);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "80\nHello, 4!\n7\n",
        "bootstrap plugin run failed: {}",
        text(&run)
    );
}

