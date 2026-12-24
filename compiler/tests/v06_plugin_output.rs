//! v0.6.10 integration tests: configurable dynamic plugin library output.
//!
//! Dynamic plugin `.dll`/`.so` files are named `<alias>.<version>.<ext>` with
//! `<version>` from `[package] version`. The output directory comes from
//! `[plugins.<alias>] output`, then `[build] plugin-output`, then the default:
//! the main program's directory for `build` and `dist/<alias>/<target>/` for
//! `run`. Package metadata (`.h`, `.tessabi.json`, `.tlb`, `tess_abi.h`)
//! always stays under `dist/`.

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

fn temp_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v0610-plugin-output-{label}-{}-{stamp}",
        std::process::id()
    ));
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

fn lib_ext() -> &'static str {
    if cfg!(windows) {
        "dll"
    } else {
        "so"
    }
}

fn lib_file(dir: &Path, sub: &str, name: &str) -> PathBuf {
    if sub.is_empty() {
        dir.join(name)
    } else {
        dir.join(sub).join(name)
    }
}

fn default_lib(dir: &Path, version: &str) -> PathBuf {
    lib_file(
        dir,
        "host/src",
        &format!("math.{version}.{}", lib_ext()),
    )
}

fn old_default_lib(dir: &Path) -> PathBuf {
    dir.join("dist")
        .join("math")
        .join(tessrc::target::TargetSpec::host_triple())
        .join(format!("math.{}", lib_ext()))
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

fn assert_runs(dir: &Path, exe_path: &Path) {
    let run = run_exe(exe_path, dir);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "3\nHello, 4!\n7\n",
        "host run failed: {}",
        text(&run)
    );
}

fn assert_package_artifacts(dir: &Path) {
    for name in ["math.tlb", "math.h", "math.tessabi.json"] {
        assert!(
            dir.join("dist").join("math").join(name).is_file(),
            "package artifact dist/math/{name} missing"
        );
    }
    assert!(
        dir.join("dist").join("tess_abi.h").is_file(),
        "dist/tess_abi.h missing"
    );
}

#[test]
fn default_build_places_library_next_to_main_program() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("default");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "default plugin build failed: {}",
        text(&build)
    );
    let lib = default_lib(&dir, "0.3.0");
    assert!(lib.is_file(), "expected {}: {}", lib.display(), text(&build));
    assert!(
        !old_default_lib(&dir).exists(),
        "legacy dist/<alias>/<target>/ library must not be written"
    );
    assert_package_artifacts(&dir);
    assert_runs(&dir, &exe(&dir, "main"));

    let first = fs::read(&lib).expect("read first library");
    let again = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(again.status.success(), "rebuild failed: {}", text(&again));
    let second = fs::read(&lib).expect("read second library");
    assert_eq!(first, second, "plugin library must be deterministic");
}

#[test]
fn output_flag_moves_library_and_keeps_package_artifacts() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("output-flag");
    let out_exe = dir.join("out").join(format!(
        "app{}",
        std::env::consts::EXE_SUFFIX
    ));
    let out_exe_text = out_exe.to_string_lossy().to_string();
    let build = tessrc(
        &dir,
        &[
            "build",
            "--manifest",
            "tess.toml",
            "-o",
            &out_exe_text,
            "host/src/main.tess",
        ],
    );
    assert!(
        build.status.success(),
        "-o plugin build failed: {}",
        text(&build)
    );
    let lib = lib_file(
        &dir,
        "out",
        &format!("math.0.3.0.{}", lib_ext()),
    );
    assert!(
        lib.is_file(),
        "expected library next to -o output {}: {}",
        lib.display(),
        text(&build)
    );
    assert!(
        !old_default_lib(&dir).exists(),
        "legacy dist/<alias>/<target>/ library must not be written"
    );
    assert_package_artifacts(&dir);
    assert_runs(&dir, &out_exe);
}

#[test]
fn plugin_output_config_and_per_plugin_override() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("configured");
    let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
    let global = manifest.replace(
        "[build]\nplugin-mode = \"dynamic\"",
        "[build]\nplugin-mode = \"dynamic\"\nplugin-output = \"out/plugins\"",
    );
    fs::write(dir.join("tess.toml"), &global).expect("write manifest");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "configured plugin build failed: {}",
        text(&build)
    );
    let lib = lib_file(
        &dir,
        "out/plugins",
        &format!("math.0.3.0.{}", lib_ext()),
    );
    assert!(
        lib.is_file(),
        "expected configured output {}: {}",
        lib.display(),
        text(&build)
    );
    assert_package_artifacts(&dir);
    assert_runs(&dir, &exe(&dir, "main"));

    // Per-plugin `output` overrides `[build] plugin-output`.
    let overridden = global.replace(
        "source = \"math/src/math.tess\"",
        "source = \"math/src/math.tess\"\noutput = \"out/mathlib\"",
    );
    let override_dir = temp_project("override");
    fs::write(override_dir.join("tess.toml"), &overridden).expect("write manifest");
    let build = tessrc(
        &override_dir,
        &[
            "build",
            "--manifest",
            "tess.toml",
            "host/src/main.tess",
        ],
    );
    assert!(
        build.status.success(),
        "override plugin build failed: {}",
        text(&build)
    );
    let lib = lib_file(
        &override_dir,
        "out/mathlib",
        &format!("math.0.3.0.{}", lib_ext()),
    );
    assert!(
        lib.is_file(),
        "expected per-plugin override output {}: {}",
        lib.display(),
        text(&build)
    );
    assert!(
        !override_dir
            .join("out")
            .join("plugins")
            .join(format!("math.0.3.0.{}", lib_ext()))
            .exists(),
        "per-plugin output must override [build] plugin-output"
    );
    assert_runs(&override_dir, &exe(&override_dir, "main"));
}

#[test]
fn package_version_is_part_of_library_name() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("version");
    let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
    fs::write(
        dir.join("tess.toml"),
        manifest.replace("version = \"0.3.0\"", "version = \"1.2.3\""),
    )
    .expect("write manifest");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "versioned plugin build failed: {}",
        text(&build)
    );
    let lib = default_lib(&dir, "1.2.3");
    assert!(
        lib.is_file(),
        "expected versioned library {}: {}",
        lib.display(),
        text(&build)
    );
    assert!(
        !default_lib(&dir, "0.3.0").exists(),
        "old version library must not be written"
    );
    assert_runs(&dir, &exe(&dir, "main"));
}

#[test]
fn run_keeps_dist_layout_unless_configured() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("run");
    let run = tessrc(&dir, &["run", "--manifest", "tess.toml", "host/src/main.tess"]);
    assert!(
        run.status.success(),
        "plugin run failed: {}",
        text(&run)
    );
    assert!(
        text(&run).contains("3\nHello, 4!\n7\n"),
        "unexpected run stdout: {}",
        text(&run)
    );
    let legacy = dir
        .join("dist")
        .join("math")
        .join(tessrc::target::TargetSpec::host_triple())
        .join(format!("math.0.3.0.{}", lib_ext()));
    assert!(
        legacy.is_file(),
        "unconfigured run must keep dist layout {}",
        legacy.display()
    );

    let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
    fs::write(
        dir.join("tess.toml"),
        manifest.replace(
            "[build]\nplugin-mode = \"dynamic\"",
            "[build]\nplugin-mode = \"dynamic\"\nplugin-output = \"out/plugins\"",
        ),
    )
    .expect("write manifest");
    let run = tessrc(&dir, &["run", "--manifest", "tess.toml", "host/src/main.tess"]);
    assert!(run.status.success(), "configured run failed: {}", text(&run));
    let configured = lib_file(
        &dir,
        "out/plugins",
        &format!("math.0.3.0.{}", lib_ext()),
    );
    assert!(
        configured.is_file(),
        "configured run must write {}",
        configured.display()
    );
    assert_package_artifacts(&dir);
}

#[test]
fn invalid_output_paths_are_rejected() {
    for (label, replacement) in [
        (
            "global-parent",
            "[build]\nplugin-mode = \"dynamic\"\nplugin-output = \"../escape\"",
        ),
        (
            "global-absolute",
            "[build]\nplugin-mode = \"dynamic\"\nplugin-output = \"/abs/plugins\"",
        ),
    ] {
        let dir = temp_project(label);
        let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
        fs::write(
            dir.join("tess.toml"),
            manifest.replace("[build]\nplugin-mode = \"dynamic\"", replacement),
        )
        .expect("write manifest");
        let build = tessrc(
            &dir,
            &["build", "--manifest", "tess.toml", "host/src/main.tess"],
        );
        assert!(
            !build.status.success(),
            "{label}: invalid plugin-output must fail: {}",
            text(&build)
        );
        let combined = text(&build);
        assert!(
            combined.contains("E9007"),
            "{label}: expected E9007: {combined}"
        );
        assert!(
            !default_lib(&dir, "0.3.0").exists(),
            "{label}: invalid configuration must not write a library"
        );
        assert!(
            !exe(&dir, "main").exists(),
            "{label}: invalid configuration must not write an executable"
        );
    }

    for (label, replacement) in [
        ("plugin-parent", "../escape"),
        ("plugin-absolute", "\\abs\\plugins"),
    ] {
        let dir = temp_project(label);
        let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
        fs::write(
            dir.join("tess.toml"),
            manifest.replace(
                "source = \"math/src/math.tess\"",
                &format!(
                    "source = \"math/src/math.tess\"\noutput = \"{}\"",
                    replacement.replace('\\', "\\\\")
                ),
            ),
        )
        .expect("write manifest");
        let build = tessrc(
            &dir,
            &["build", "--manifest", "tess.toml", "host/src/main.tess"],
        );
        assert!(
            !build.status.success(),
            "{label}: invalid plugin output must fail: {}",
            text(&build)
        );
        let combined = text(&build);
        assert!(
            combined.contains("E9007"),
            "{label}: expected E9007: {combined}"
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
        let cap = memguard::budget_for(1536, "v06_plugin_output bootstrap")?;
        let dir = std::env::temp_dir().join(format!(
            "tess-v0610-plugin-output-boot-{}",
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

fn bootstrap_build(compiler: &Path, dir: &Path) -> Output {
    Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(dir)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap plugin build")
}

/// v0.6.10: the self-hosted compiler mirrors the output path rules.
#[test]
fn bootstrap_respects_default_and_configured_output() {
    if !native_backend_available() {
        return;
    }
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_respects_default_and_configured_output: memory budget");
        return;
    };

    let default_dir = temp_project("boot-default");
    let build = bootstrap_build(compiler, &default_dir);
    assert!(
        build.status.success(),
        "bootstrap default plugin build failed: {}",
        text(&build)
    );
    let lib = default_lib(&default_dir, "0.3.0");
    assert!(
        lib.is_file(),
        "bootstrap default library missing at {}: {}",
        lib.display(),
        text(&build)
    );
    assert_package_artifacts(&default_dir);
    assert_runs(&default_dir, &exe(&default_dir, "main"));

    let configured_dir = temp_project("boot-configured");
    let manifest = fs::read_to_string(configured_dir.join("tess.toml")).expect("manifest");
    fs::write(
        configured_dir.join("tess.toml"),
        manifest.replace(
            "[build]\nplugin-mode = \"dynamic\"",
            "[build]\nplugin-mode = \"dynamic\"\nplugin-output = \"out/plugins\"",
        ),
    )
    .expect("write manifest");
    let build = bootstrap_build(compiler, &configured_dir);
    assert!(
        build.status.success(),
        "bootstrap configured plugin build failed: {}",
        text(&build)
    );
    let lib = lib_file(
        &configured_dir,
        "out/plugins",
        &format!("math.0.3.0.{}", lib_ext()),
    );
    assert!(
        lib.is_file(),
        "bootstrap configured library missing at {}: {}",
        lib.display(),
        text(&build)
    );
    assert_runs(&configured_dir, &exe(&configured_dir, "main"));

    // The reference compiler and the bootstrap produce identical libraries.
    let ref_dir = temp_project("ref-configured");
    fs::write(
        ref_dir.join("tess.toml"),
        fs::read_to_string(configured_dir.join("tess.toml")).expect("manifest"),
    )
    .expect("write manifest");
    let ref_build = tessrc(
        &ref_dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        ref_build.status.success(),
        "reference configured build failed: {}",
        text(&ref_build)
    );
    let ref_lib = fs::read(lib_file(
        &ref_dir,
        "out/plugins",
        &format!("math.0.3.0.{}", lib_ext()),
    ))
    .expect("read reference library");
    let boot_lib = fs::read(&lib).expect("read bootstrap library");
    assert_eq!(
        boot_lib, ref_lib,
        "bootstrap and reference configured plugin libraries must be byte-identical"
    );
}
