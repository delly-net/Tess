//! v0.6.7 integration tests: standalone plugin library `.tlb` builds and the
//! `.tlb`-only dynamic plugin reference.
//!
//! `build --plugin-mode=dynamic <plugin-source.tess>` compiles a manifest
//! declared plugin `source` (or `[lib] root`) to `<stem>.tlb` next to the
//! source without requiring `main`; `[plugins.<alias>]` no longer accepts the
//! removed `path` key.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::tlb;

#[path = "support/memguard.rs"]
mod memguard;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn plugin_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn cdylib_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cdylib")
        .join("math")
}

fn temp_project(label: &str, source: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v067-plugin-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(source, &dir);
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

fn output_text(output: &Output) -> String {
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

#[test]
fn plugin_source_builds_standalone_tlb_without_main() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("standalone", &plugin_fixture());
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(
        build.status.success(),
        "standalone plugin build failed: {}",
        output_text(&build)
    );
    let tlb_path = dir.join("math").join("src").join("math.tlb");
    assert!(
        tlb_path.is_file(),
        "expected `{}`, stdout: {}",
        tlb_path.display(),
        output_text(&build)
    );
    assert!(
        !dir.join("dist").exists(),
        "standalone plugin build must not create dist/"
    );
    let archive =
        tlb::unpack_tlb(&fs::read(&tlb_path).expect("read tlb")).expect("valid tlb archive");
    assert_eq!(archive.meta.alias, "math");
    assert_eq!(archive.meta.entry, "src/math.tess");
    assert!(archive.entry("plugin.mb").is_some(), "plugin.mb missing");
    assert!(
        archive.entry("math.tessabi.json").is_some(),
        "contract missing"
    );
    assert!(archive.entry("math.h").is_some(), "header missing");
    assert!(
        archive.entry("src/math.tess").is_some(),
        "entry source missing"
    );

    let first = fs::read(&tlb_path).expect("read first tlb");
    let again = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(again.status.success(), "second build failed");
    let second = fs::read(&tlb_path).expect("read second tlb");
    assert_eq!(first, second, "standalone tlb must be deterministic");
}

#[test]
fn standalone_tlb_can_be_referenced_by_host() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("tlb-ref", &plugin_fixture());
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(
        build.status.success(),
        "standalone build failed: {}",
        output_text(&build)
    );
    fs::write(
        dir.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n\
         [plugins.math]\ntlb = \"math/src/math.tlb\"\n",
    )
    .expect("write manifest");
    let host = tessrc(&dir, &["build", "host/src/main.tess"]);
    assert!(
        host.status.success(),
        "host build from standalone tlb failed: {}",
        output_text(&host)
    );
    let exe = dir.join("host").join("src").join(format!(
        "main{}",
        std::env::consts::EXE_SUFFIX
    ));
    let run = run_exe(&exe, &dir);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "3\nHello, 4!\n7\n"
    );
}

#[test]
fn lib_root_builds_standalone_tlb() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("lib-root", &cdylib_fixture());
    let build = tessrc(&dir, &["build", "--plugin-mode=dynamic", "src/math.tess"]);
    assert!(
        build.status.success(),
        "lib-root standalone build failed: {}",
        output_text(&build)
    );
    let tlb_path = dir.join("src").join("math.tlb");
    assert!(tlb_path.is_file(), "src/math.tlb missing");
    assert!(!dir.join("dist").exists(), "must not create dist/");
    let archive =
        tlb::unpack_tlb(&fs::read(&tlb_path).expect("read tlb")).expect("valid tlb");
    assert_eq!(archive.meta.alias, "math");
    assert_eq!(archive.meta.entry, "src/math.tess");
    let contract = String::from_utf8(
        archive
            .entry("math.tessabi.json")
            .expect("contract")
            .to_vec(),
    )
    .expect("contract utf8");
    assert!(contract.contains("\"schema\": \"tess-abi/1\""));

    let custom = tessrc(
        &dir,
        &[
            "build",
            "--plugin-mode=dynamic",
            "-o",
            "out/custom.tlb",
            "src/math.tess",
        ],
    );
    assert!(
        custom.status.success(),
        "custom output failed: {}",
        output_text(&custom)
    );
    assert!(dir.join("out").join("custom.tlb").is_file());
}

#[test]
fn plugin_mode_failures_are_explicit() {
    let dir = std::env::temp_dir().join(format!(
        "tess-v067-plugin-no-manifest-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::copy(
        plugin_fixture().join("math").join("src").join("math.tess"),
        dir.join("math.tess"),
    )
    .expect("copy source");

    let no_manifest = tessrc(&dir, &["build", "--plugin-mode=dynamic", "math.tess"]);
    assert_eq!(
        no_manifest.status.code(),
        Some(2),
        "expected exit 2: {}",
        output_text(&no_manifest)
    );
    let combined = output_text(&no_manifest);
    assert!(combined.contains("E4020"), "expected E4020: {combined}");
    assert!(
        combined.contains("--plugin-mode"),
        "expected plugin-mode hint: {combined}"
    );
    assert!(
        !combined.contains("E3001"),
        "must not report missing main: {combined}"
    );

    let invalid = tessrc(&dir, &["build", "--plugin-mode=xxx", "math.tess"]);
    assert_eq!(
        invalid.status.code(),
        Some(2),
        "expected exit 2: {}",
        output_text(&invalid)
    );
    let combined = output_text(&invalid);
    assert!(
        combined.contains("`--plugin-mode` must be `dynamic` or `static`"),
        "expected plugin-mode value error: {combined}"
    );
}

#[test]
fn manifest_path_field_is_rejected() {
    let dir = temp_project("path-removed", &plugin_fixture());
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace(
            "source = \"math/src/math.tess\"",
            "path = \"dist/math/math.dll\"",
        );
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let output = tessrc(
        &dir,
        &["check", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        !output.status.success(),
        "path manifest must fail: {}",
        output_text(&output)
    );
    let combined = output_text(&output);
    assert!(combined.contains("E9004"), "expected E9004: {combined}");
    assert!(
        combined.contains("unknown key `path`"),
        "expected unknown key path: {combined}"
    );
}

#[test]
fn unmatched_plugin_mode_input_without_main_reports_e4020() {
    let dir = temp_project("unmatched", &plugin_fixture());
    fs::write(
        dir.join("host").join("src").join("nomain.tess"),
        "fn helper() -> Int {\n    return 1;\n}\n",
    )
    .expect("write helper source");
    let output = tessrc(
        &dir,
        &[
            "build",
            "--plugin-mode=dynamic",
            "host/src/nomain.tess",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit 2: {}",
        output_text(&output)
    );
    let combined = output_text(&output);
    assert!(combined.contains("E4020"), "expected E4020: {combined}");
    assert!(
        combined.contains("--plugin-mode"),
        "expected plugin-mode message: {combined}"
    );
    assert!(
        !combined.contains("E3001"),
        "must not report missing main: {combined}"
    );
    assert!(
        !dir.join("host").join("src").join(format!(
            "nomain{}",
            std::env::consts::EXE_SUFFIX
        ))
        .exists(),
        "no executable may be written"
    );

    // v0.6.22: static standalone builds are accepted and produce the same
    // archive as dynamic builds when every dependency is static (this fixture
    // has no dependencies).
    let static_build = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "math/src/math.tess"],
    );
    assert!(
        static_build.status.success(),
        "static standalone build failed: {}",
        output_text(&static_build)
    );
    let static_tlb = fs::read(dir.join("math").join("src").join("math.tlb"))
        .expect("static standalone tlb");
    let dynamic_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "math/src/math.tess"],
    );
    assert!(
        dynamic_build.status.success(),
        "dynamic standalone build failed: {}",
        output_text(&dynamic_build)
    );
    let dynamic_tlb = fs::read(dir.join("math").join("src").join("math.tlb"))
        .expect("dynamic standalone tlb");
    assert_eq!(
        static_tlb, dynamic_tlb,
        "static standalone tlb must match the dynamic archive"
    );
}

fn runtime_dir() -> PathBuf {
    repo_root().join("runtime")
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
        let cap = memguard::budget_for(1536, "v06_plugin_lib bootstrap")?;
        let dir = std::env::temp_dir().join(format!(
            "tess-v067-plugin-boot-{}",
            std::process::id()
        ));
        let output = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
        let entry = repo_root()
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
fn bootstrap_standalone_tlb_matches_reference() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_standalone_tlb_matches_reference: memory budget");
        return;
    };
    let ref_dir = temp_project("parity-ref", &plugin_fixture());
    let boot_dir = temp_project("parity-boot", &plugin_fixture());
    let ref_build = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(["build", "--plugin-mode=dynamic", "math/src/math.tess"])
        .current_dir(&ref_dir)
        .output()
        .expect("reference standalone build");
    assert!(
        ref_build.status.success(),
        "reference build failed: {}{}",
        String::from_utf8_lossy(&ref_build.stdout),
        String::from_utf8_lossy(&ref_build.stderr)
    );
    let boot_build = Command::new(compiler)
        .args(["build", "--plugin-mode=dynamic", "math/src/math.tess"])
        .current_dir(&boot_dir)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap standalone build");
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}{}",
        String::from_utf8_lossy(&boot_build.stdout),
        String::from_utf8_lossy(&boot_build.stderr)
    );
    let ref_tlb = fs::read(ref_dir.join("math").join("src").join("math.tlb"))
        .expect("reference tlb");
    let boot_tlb = fs::read(boot_dir.join("math").join("src").join("math.tlb"))
        .expect("bootstrap tlb");
    assert_eq!(
        ref_tlb, boot_tlb,
        "tessrc and tessc standalone `.tlb` must be byte-identical"
    );

    // v0.6.22: static standalone builds mirror the reference and produce the
    // same archive as dynamic builds.
    for (dir, is_boot) in [(&ref_dir, false), (&boot_dir, true)] {
        let mut command = if is_boot {
            let mut boot = Command::new(compiler);
            boot.env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
                .env("TESS_RUNTIME_DIR", runtime_dir())
                .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
            boot
        } else {
            Command::new(env!("CARGO_BIN_EXE_tessrc"))
        };
        let output = command
            .args(["build", "--plugin-mode=static", "math/src/math.tess"])
            .current_dir(dir)
            .output()
            .expect("static standalone build");
        assert!(
            output.status.success(),
            "static standalone build failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let tlb = fs::read(dir.join("math").join("src").join("math.tlb")).expect("static tlb");
        assert_eq!(
            tlb, ref_tlb,
            "static standalone `.tlb` must match the dynamic reference archive"
        );
    }

    let entry = repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess");
    let digest = Command::new(compiler)
        .arg("--diag-digest")
        .arg(&entry)
        .env("PATH", "")
        .output()
        .expect("run --diag-digest");
    assert!(
        digest.status.success(),
        "bootstrap self-check failed:\n{}{}",
        String::from_utf8_lossy(&digest.stdout),
        String::from_utf8_lossy(&digest.stderr)
    );
    assert!(
        digest.stdout.is_empty(),
        "bootstrap self-check reported diagnostics:\n{}",
        String::from_utf8_lossy(&digest.stdout)
    );
}

/// v0.6.8: static `.tlb` builds must unpack packaged sources without any
/// external `cmd`/`mkdir` process. `PATH` is empty and `dist/` does not exist
/// before the build, so directory creation has to go through the native
/// runtime `mkdir` primitive.
#[test]
fn bootstrap_static_tlb_build_unpacks_with_empty_path() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_static_tlb_build_unpacks_with_empty_path: memory budget");
        return;
    };
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("bootstrap-static-tlb", &plugin_fixture());
    let standalone = Command::new(compiler)
        .args(["build", "--plugin-mode=dynamic", "math/src/math.tess"])
        .current_dir(&dir)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap standalone build");
    assert!(
        standalone.status.success(),
        "bootstrap standalone tlb build failed: {}",
        output_text(&standalone)
    );
    fs::write(
        dir.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"static\"\n\n\
         [plugins.math]\ntlb = \"math/src/math.tlb\"\n",
    )
    .expect("write manifest");
    assert!(!dir.join("dist").exists(), "dist/ must not exist before build");
    let host = Command::new(compiler)
        .arg("build")
        .arg("host/src/main.tess")
        .current_dir(&dir)
        .env("PATH", "")
        .env("TESS_AS", dir.join("missing-as"))
        .env("TESS_CC", dir.join("missing-cc"))
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap static tlb build");
    assert!(
        host.status.success(),
        "bootstrap static tlb build failed: {}",
        output_text(&host)
    );
    assert!(
        dir.join("dist")
            .join("math")
            .join("src")
            .join("math.tess")
            .is_file(),
        "unpacked plugin source missing"
    );
    let exe = dir
        .join("host")
        .join("src")
        .join(format!("main{}", std::env::consts::EXE_SUFFIX));
    let run = run_exe(&exe, &dir);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "3\nHello, 4!\n7\n"
    );
}

fn extprobe_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("extprobe")
}

/// Select the host platform's extprobe entry source (default libc/kernel32
/// `extern fn` plus a named third-party library `extern "..." fn`).
fn install_extprobe_source(dir: &Path) {
    let name = if cfg!(windows) {
        "extprobe_windows.tess"
    } else {
        "extprobe_linux.tess"
    };
    let source = fs::read_to_string(dir.join("extprobe").join("src").join(name))
        .expect("read extprobe platform source");
    fs::write(dir.join("extprobe").join("src").join("extprobe.tess"), source)
        .expect("write extprobe entry source");
}

fn extprobe_tlb_manifest() -> &'static str {
    "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n\
     [plugins.extprobe]\ntlb = \"extprobe/src/extprobe.tlb\"\n"
}

fn assert_host_prints_true(dir: &Path, output: &Output) {
    assert!(
        output.status.success(),
        "host build failed: {}",
        output_text(output)
    );
    let exe = dir.join("host").join("src").join(format!(
        "main{}",
        std::env::consts::EXE_SUFFIX
    ));
    let run = run_exe(&exe, dir);
    assert!(
        run.status.success(),
        "host run failed: {}",
        output_text(&run)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "true"
    );
}

/// v0.6.9: dynamic plugin builds must forward `extern [ "library" ] fn`
/// declarations to `tess-link` for both `source` and `tlb` references.
#[test]
fn dynamic_plugin_links_declared_extern_libraries() {
    if !native_backend_available() {
        return;
    }
    let source_dir = temp_project("ext-source", &extprobe_fixture());
    install_extprobe_source(&source_dir);
    let source_host = tessrc(&source_dir, &["build", "host/src/main.tess"]);
    assert_host_prints_true(&source_dir, &source_host);

    let tlb_dir = temp_project("ext-tlb", &extprobe_fixture());
    install_extprobe_source(&tlb_dir);
    let standalone = tessrc(
        &tlb_dir,
        &["build", "--plugin-mode=dynamic", "extprobe/src/extprobe.tess"],
    );
    assert!(
        standalone.status.success(),
        "standalone extprobe tlb build failed: {}",
        output_text(&standalone)
    );
    assert!(
        tlb_dir
            .join("extprobe")
            .join("src")
            .join("extprobe.tlb")
            .is_file(),
        "extprobe.tlb missing"
    );
    fs::write(tlb_dir.join("tess.toml"), extprobe_tlb_manifest())
        .expect("write tlb manifest");
    let tlb_host = tessrc(&tlb_dir, &["build", "host/src/main.tess"]);
    assert_host_prints_true(&tlb_dir, &tlb_host);
}

/// v0.6.9: the self-hosted bootstrap compiler must also forward declared
/// `extern` imports when rebuilding a dynamic plugin from `.tlb` (or source).
#[test]
fn bootstrap_dynamic_plugin_links_declared_extern_libraries() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_dynamic_plugin_links_declared_extern_libraries: memory budget");
        return;
    };
    if !native_backend_available() {
        return;
    }

    let source_dir = temp_project("boot-ext-source", &extprobe_fixture());
    install_extprobe_source(&source_dir);
    let source_host = Command::new(compiler)
        .arg("build")
        .arg("host/src/main.tess")
        .current_dir(&source_dir)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap source plugin build");
    assert_host_prints_true(&source_dir, &source_host);

    let tlb_dir = temp_project("boot-ext-tlb", &extprobe_fixture());
    install_extprobe_source(&tlb_dir);
    let standalone = Command::new(compiler)
        .args(["build", "--plugin-mode=dynamic", "extprobe/src/extprobe.tess"])
        .current_dir(&tlb_dir)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap standalone extprobe build");
    assert!(
        standalone.status.success(),
        "bootstrap standalone extprobe tlb build failed: {}",
        output_text(&standalone)
    );
    fs::write(tlb_dir.join("tess.toml"), extprobe_tlb_manifest())
        .expect("write tlb manifest");
    let tlb_host = Command::new(compiler)
        .arg("build")
        .arg("host/src/main.tess")
        .current_dir(&tlb_dir)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap tlb plugin build");
    assert_host_prints_true(&tlb_dir, &tlb_host);
}

/// v0.6.12: the bootstrap compiler must reject `static` builds whose subject
/// references a `dynamic` dependency, both from the manifest and when the
/// dependency is embedded in a `.tlb` archive.
#[test]
fn bootstrap_static_rejects_dynamic_dependency() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_static_rejects_dynamic_dependency: memory budget");
        return;
    };
    if !native_backend_available() {
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("deps");

    // Manifest `export = "dynamic"` + host `--plugin-mode=static`.
    let dir = temp_project("boot-static-dyn-manifest", &fixture);
    let manifest_path = dir.join("tess.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("read manifest");
    fs::write(
        &manifest_path,
        manifest.replacen("export = \"static\"", "export = \"dynamic\"", 1),
    )
    .expect("write manifest");
    let rejected = Command::new(compiler)
        .args(["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"])
        .current_dir(&dir)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap static manifest build");
    assert!(!rejected.status.success(), "static build must reject dynamic dependency");
    let text = output_text(&rejected);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(text.contains("--plugin-mode=dynamic"), "expected hint: {text}");

    // `.tlb` with an embedded `dynamic` dependency + host static mode.
    let dir = temp_project("boot-static-dyn-tlb", &fixture);
    let manifest_path = dir.join("tess.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("read manifest");
    fs::write(
        &manifest_path,
        manifest.replacen("export = \"static\"", "export = \"dynamic\"", 1),
    )
    .expect("write manifest");
    let outer_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        outer_build.status.success(),
        "outer build failed: {}",
        output_text(&outer_build)
    );
    fs::write(
        dir.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[plugins.outer]\ntlb = \"outer/src/outer.tlb\"\n",
    )
    .expect("write tlb manifest");
    let rejected = Command::new(compiler)
        .args(["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"])
        .current_dir(&dir)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("bootstrap static tlb build");
    assert!(!rejected.status.success(), "static build must reject embedded dynamic dependency");
    let text = output_text(&rejected);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(text.contains("dep"), "expected dependency alias: {text}");
    assert!(text.contains("--plugin-mode=dynamic"), "expected hint: {text}");
}
