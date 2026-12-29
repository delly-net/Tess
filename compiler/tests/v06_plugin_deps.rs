//! v0.6.11 integration tests: a plugin may call another plugin declared in
//! `tess.toml` with `export = "static" | "dynamic"`.
//!
//! * `static` merges the dependency source into the current plugin's module
//!   graph and packs it under `src/deps/<alias>/` of the `.tlb`.
//! * `dynamic` copies the dependency's `plugin.mb` + contract under
//!   `deps/<alias>/` and the current plugin bridges to its shared library.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::tlb;

#[path = "support/memguard.rs"]
mod memguard;

fn deps_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("deps")
}

fn temp_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v0611-plugin-deps-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(&deps_fixture(), &dir);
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

fn rewrite_manifest(dir: &Path, from: &str, to: &str) {
    let path = dir.join("tess.toml");
    let text = fs::read_to_string(&path).expect("read manifest");
    assert!(text.contains(from), "manifest missing `{from}`:\n{text}");
    fs::write(&path, text.replacen(from, to, 1)).expect("write manifest");
}

fn run_host(dir: &Path, exe: &Path) -> Output {
    Command::new(exe).current_dir(dir).output().expect("run host")
}

#[test]
fn static_dependency_merges_into_plugin_tlb_and_runs() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        build.status.success(),
        "standalone outer build failed: {}",
        output_text(&build)
    );
    let archive =
        tlb::unpack_tlb(&fs::read(dir.join("outer/src/outer.tlb")).expect("outer tlb"))
            .expect("unpack outer tlb");
    assert!(archive.entry("src/outer.tess").is_some());
    assert!(
        archive.entry("src/deps/dep/dep.tess").is_some(),
        "static dependency source missing: {:?}",
        archive.meta.files
    );
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].alias, "dep");
    assert_eq!(archive.meta.deps[0].export, "static");
    assert_eq!(archive.meta.deps[0].entry, "src/deps/dep/dep.tess");

    let host = tessrc(&dir, &["build", "host/src/main.tess", "-o", "host/app.exe"]);
    assert!(host.status.success(), "host build failed: {}", output_text(&host));
    let run = run_host(&dir, &dir.join("host/app.exe"));
    assert!(run.status.success(), "run failed: {}", output_text(&run));
    assert!(output_text(&run).contains("10 dep"), "stdout: {}", output_text(&run));
}

#[test]
fn dynamic_dependency_copies_mb_and_runs() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("dynamic");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        build.status.success(),
        "standalone outer build failed: {}",
        output_text(&build)
    );
    let archive =
        tlb::unpack_tlb(&fs::read(dir.join("outer/src/outer.tlb")).expect("outer tlb"))
            .expect("unpack outer tlb");
    assert!(
        archive.entry("deps/dep/plugin.mb").is_some(),
        "dynamic dependency mb missing: {:?}",
        archive.meta.files
    );
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert!(archive.entry("bridge.s").is_some());
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].export, "dynamic");

    let host = tessrc(&dir, &["build", "host/src/main.tess", "-o", "host/app.exe"]);
    assert!(host.status.success(), "host build failed: {}", output_text(&host));
    let run = run_host(&dir, &dir.join("host/app.exe"));
    assert!(run.status.success(), "run failed: {}", output_text(&run));
    assert!(output_text(&run).contains("10 dep"), "stdout: {}", output_text(&run));
}

#[test]
fn dynamic_dependency_from_tlb_and_host_tlb_consumption() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("dynamic-tlb");
    // Build the dependency `.tlb` first.
    let dep_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "dep/src/dep.tess"],
    );
    assert!(
        dep_build.status.success(),
        "dep build failed: {}",
        output_text(&dep_build)
    );
    // Switch the manifest to a `.tlb` dependency with dynamic export.
    rewrite_manifest(
        &dir,
        "abi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\nexport = \"static\"",
        "tlb = \"dep/src/dep.tlb\"\nexport = \"dynamic\"",
    );
    let outer_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        outer_build.status.success(),
        "outer build failed: {}",
        output_text(&outer_build)
    );
    let archive =
        tlb::unpack_tlb(&fs::read(dir.join("outer/src/outer.tlb")).expect("outer tlb"))
            .expect("unpack outer tlb");
    assert!(archive.entry("deps/dep/plugin.mb").is_some());
    assert_eq!(archive.meta.deps[0].export, "dynamic");

    // Host consumes only the prebuilt outer `.tlb`.
    rewrite_manifest(
        &dir,
        "[plugins.dep]\ntlb = \"dep/src/dep.tlb\"\nexport = \"dynamic\"\n\n[plugins.outer]\nabi = \"outer.tessabi.json\"\nsource = \"outer/src/outer.tess\"",
        "[plugins.outer]\ntlb = \"outer/src/outer.tlb\"",
    );
    let host = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "host/src/main.tess", "-o", "host/app.exe"],
    );
    assert!(host.status.success(), "host build failed: {}", output_text(&host));
    let run = run_host(&dir, &dir.join("host/app.exe"));
    assert!(run.status.success(), "run failed: {}", output_text(&run));
    assert!(output_text(&run).contains("10 dep"), "stdout: {}", output_text(&run));
}

#[test]
fn host_static_consumes_tlb_with_merged_dependency() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("host-static");
    let outer_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        outer_build.status.success(),
        "outer build failed: {}",
        output_text(&outer_build)
    );
    rewrite_manifest(
        &dir,
        "[plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\nexport = \"static\"\n\n[plugins.outer]\nabi = \"outer.tessabi.json\"\nsource = \"outer/src/outer.tess\"",
        "[plugins.outer]\ntlb = \"outer/src/outer.tlb\"",
    );
    let host = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"],
    );
    assert!(host.status.success(), "host static build failed: {}", output_text(&host));
    let run = run_host(&dir, &dir.join("host/app.exe"));
    assert!(run.status.success(), "run failed: {}", output_text(&run));
    assert!(output_text(&run).contains("10 dep"), "stdout: {}", output_text(&run));
}

#[test]
fn missing_or_invalid_export_reports_e9008() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("missing-export");
    rewrite_manifest(&dir, "export = \"static\"\n", "");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(!build.status.success(), "missing export must fail");
    assert!(
        output_text(&build).contains("E9008"),
        "expected E9008: {}",
        output_text(&build)
    );

    let dir = temp_project("invalid-export");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"bogus\"");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(!build.status.success(), "invalid export must fail");
    assert!(
        output_text(&build).contains("E9008"),
        "expected E9008: {}",
        output_text(&build)
    );
}

#[test]
fn static_subject_rejects_manifest_dynamic_dependency() {
    if !native_backend_available() {
        return;
    }
    // Host `--plugin-mode=static` with a manifest `export = "dynamic"`.
    let dir = temp_project("static-subject-dynamic-export");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"],
    );
    assert!(!build.status.success(), "static build must reject a dynamic dependency");
    let text = output_text(&build);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(
        text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {text}"
    );

    // `[build] plugin-mode = "static"` without the CLI flag must also reject.
    let dir = temp_project("static-manifest-mode-dynamic-export");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    rewrite_manifest(&dir, "plugin-mode = \"dynamic\"", "plugin-mode = \"static\"");
    let build = tessrc(&dir, &["build", "host/src/main.tess", "-o", "host/app.exe"]);
    assert!(!build.status.success(), "manifest static build must reject a dynamic dependency");
    let text = output_text(&build);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(
        text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {text}"
    );

    // v0.6.22: standalone plugin library static builds are accepted, but a
    // dependency with `export = "dynamic"` is still rejected with E4020.
    let dir = temp_project("standalone-static-subject");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "outer/src/outer.tess"],
    );
    assert!(!build.status.success(), "standalone static build with a dynamic dependency must fail");
    let text = output_text(&build);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(
        text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {text}"
    );
}

#[test]
fn static_host_rejects_tlb_with_embedded_dynamic_dependency() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static-host-tlb-dynamic");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    let outer_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        outer_build.status.success(),
        "outer build failed: {}",
        output_text(&outer_build)
    );
    rewrite_manifest(
        &dir,
        "[plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\nexport = \"dynamic\"\n\n[plugins.outer]\nabi = \"outer.tessabi.json\"\nsource = \"outer/src/outer.tess\"",
        "[plugins.outer]\ntlb = \"outer/src/outer.tlb\"",
    );
    let host = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"],
    );
    assert!(
        !host.status.success(),
        "static host must reject a tlb with an embedded dynamic dependency"
    );
    let text = output_text(&host);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(text.contains("dep"), "expected dependency alias: {text}");
    assert!(
        text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {text}"
    );
}

#[test]
fn static_dependency_tlb_is_deterministic() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("deterministic");
    let first = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(first.status.success(), "{}", output_text(&first));
    let bytes_one = fs::read(dir.join("outer/src/outer.tlb")).expect("first tlb");
    let second = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(second.status.success(), "{}", output_text(&second));
    let bytes_two = fs::read(dir.join("outer/src/outer.tlb")).expect("second tlb");
    assert_eq!(bytes_one, bytes_two, "two builds must be byte-identical");
}

// ---------------------------------------------------------------------------
// v0.6.13: bootstrap (`tessc`) standalone plugin library dependency mirror
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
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
        let cap = memguard::budget_for(1536, "v06_plugin_deps bootstrap")?;
        let dir = std::env::temp_dir().join(format!(
            "tess-v0613-plugin-deps-boot-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).ok()?;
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

fn bootstrap_tessc(compiler: &Path, dir: &Path, args: &[&str]) -> Output {
    Command::new(compiler)
        .args(args)
        .current_dir(dir)
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap tessc")
}

fn write_dep_manifest(dir: &Path, dep_kind: &str, export: Option<&str>) {
    let export_line = match export {
        Some(mode) => format!("export = \"{mode}\"\n"),
        None => String::new(),
    };
    let dep_section = match dep_kind {
        "tlb" => format!(
            "[plugins.dep]\nabi = \"dep.tessabi.json\"\ntlb = \"dep/src/dep.tlb\"\n{export_line}"
        ),
        _ => format!(
            "[plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\n{export_line}"
        ),
    };
    let text = format!(
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n\
         [build]\nplugin-mode = \"dynamic\"\n\n\
         {dep_section}\n\
         [plugins.outer]\nabi = \"outer.tessabi.json\"\nsource = \"outer/src/outer.tess\"\n"
    );
    fs::write(dir.join("tess.toml"), text).expect("write manifest");
}

#[test]
fn bootstrap_standalone_static_dependency_matches_reference() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_standalone_static_dependency_matches_reference: memory budget");
        return;
    };
    if !native_backend_available() {
        return;
    }
    let ref_dir = temp_project("boot-static-ref");
    let boot_dir = temp_project("boot-static");
    let ref_build = tessrc(
        &ref_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_build.status.success(),
        "reference build failed: {}",
        output_text(&ref_build)
    );
    let check = bootstrap_tessc(compiler, &boot_dir, &["check", "outer/src/outer.tess"]);
    assert!(
        check.status.success(),
        "bootstrap check failed: {}",
        output_text(&check)
    );
    assert!(
        output_text(&check).contains("no errors"),
        "bootstrap check output: {}",
        output_text(&check)
    );
    let host_check = bootstrap_tessc(compiler, &boot_dir, &["check", "host/src/main.tess"]);
    assert!(
        host_check.status.success(),
        "bootstrap host check failed: {}",
        output_text(&host_check)
    );
    let boot_build = bootstrap_tessc(
        compiler,
        &boot_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}",
        output_text(&boot_build)
    );
    let ref_tlb = fs::read(ref_dir.join("outer").join("src").join("outer.tlb"))
        .expect("reference tlb");
    let boot_tlb = fs::read(boot_dir.join("outer").join("src").join("outer.tlb"))
        .expect("bootstrap tlb");
    assert_eq!(
        ref_tlb, boot_tlb,
        "bootstrap static dependency `.tlb` must match the reference byte for byte"
    );
    let archive = tlb::unpack_tlb(&boot_tlb).expect("unpack bootstrap tlb");
    assert!(
        archive.entry("src/deps/dep/dep.tess").is_some(),
        "merged dependency source missing: {:?}",
        archive.meta.files
    );
    assert!(
        archive.entry("deps/dep/dep.tessabi.json").is_some(),
        "dependency contract missing: {:?}",
        archive.meta.files
    );
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].alias, "dep");
    assert_eq!(archive.meta.deps[0].export, "static");
    assert_eq!(archive.meta.deps[0].entry, "src/deps/dep/dep.tess");
}

#[test]
fn bootstrap_standalone_dynamic_dependency_embeds_mb_and_bridge() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!(
            "skipped bootstrap_standalone_dynamic_dependency_embeds_mb_and_bridge: memory budget"
        );
        return;
    };
    if !native_backend_available() {
        return;
    }
    // Source dependency with `export = "dynamic"`.
    let ref_dir = temp_project("boot-dynamic-ref");
    let boot_dir = temp_project("boot-dynamic");
    write_dep_manifest(&ref_dir, "source", Some("dynamic"));
    write_dep_manifest(&boot_dir, "source", Some("dynamic"));
    let ref_build = tessrc(
        &ref_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_build.status.success(),
        "reference build failed: {}",
        output_text(&ref_build)
    );
    let boot_build = bootstrap_tessc(
        compiler,
        &boot_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}",
        output_text(&boot_build)
    );
    let ref_tlb = fs::read(ref_dir.join("outer").join("src").join("outer.tlb"))
        .expect("reference tlb");
    let boot_tlb = fs::read(boot_dir.join("outer").join("src").join("outer.tlb"))
        .expect("bootstrap tlb");
    let ref_archive = tlb::unpack_tlb(&ref_tlb).expect("unpack reference tlb");
    let archive = tlb::unpack_tlb(&boot_tlb).expect("unpack bootstrap tlb");
    assert!(archive.entry("deps/dep/plugin.mb").is_some());
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert!(archive.entry("bridge.s").is_some());
    assert_eq!(archive.entry("deps/dep/plugin.mb"), ref_archive.entry("deps/dep/plugin.mb"));
    assert_eq!(
        archive.entry("deps/dep/dep.tessabi.json"),
        ref_archive.entry("deps/dep/dep.tessabi.json")
    );
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].alias, "dep");
    assert_eq!(archive.meta.deps[0].export, "dynamic");
    assert_eq!(archive.meta.deps[0].entry, "");

    // `.tlb` dependency with `export = "dynamic"` + explicit `abi`.
    let ref_tlb_dir = temp_project("boot-dynamic-tlb-ref");
    let boot_tlb_dir = temp_project("boot-dynamic-tlb");
    for dir in [&ref_tlb_dir, &boot_tlb_dir] {
        let dep_build = tessrc(dir, &["build", "--plugin-mode=dynamic", "dep/src/dep.tess"]);
        assert!(
            dep_build.status.success(),
            "dep build failed: {}",
            output_text(&dep_build)
        );
        write_dep_manifest(dir, "tlb", Some("dynamic"));
    }
    let ref_outer = tessrc(
        &ref_tlb_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_outer.status.success(),
        "reference outer build failed: {}",
        output_text(&ref_outer)
    );
    let boot_outer = bootstrap_tessc(
        compiler,
        &boot_tlb_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_outer.status.success(),
        "bootstrap outer build failed: {}",
        output_text(&boot_outer)
    );
    let ref_archive = tlb::unpack_tlb(
        &fs::read(ref_tlb_dir.join("outer/src/outer.tlb")).expect("reference tlb"),
    )
    .expect("unpack reference tlb");
    let archive = tlb::unpack_tlb(
        &fs::read(boot_tlb_dir.join("outer/src/outer.tlb")).expect("bootstrap tlb"),
    )
    .expect("unpack bootstrap tlb");
    assert!(archive.entry("deps/dep/plugin.mb").is_some());
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert!(archive.entry("bridge.s").is_some());
    assert_eq!(archive.entry("deps/dep/plugin.mb"), ref_archive.entry("deps/dep/plugin.mb"));
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].export, "dynamic");
}

#[test]
fn bootstrap_standalone_tlb_dependency_static_and_missing_export() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!(
            "skipped bootstrap_standalone_tlb_dependency_static_and_missing_export: memory budget"
        );
        return;
    };
    if !native_backend_available() {
        return;
    }
    let ref_dir = temp_project("boot-tlb-static-ref");
    let boot_dir = temp_project("boot-tlb-static");
    for dir in [&ref_dir, &boot_dir] {
        let dep_build = tessrc(dir, &["build", "--plugin-mode=dynamic", "dep/src/dep.tess"]);
        assert!(
            dep_build.status.success(),
            "dep build failed: {}",
            output_text(&dep_build)
        );
        write_dep_manifest(dir, "tlb", Some("static"));
    }
    let ref_build = tessrc(
        &ref_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_build.status.success(),
        "reference build failed: {}",
        output_text(&ref_build)
    );
    let boot_build = bootstrap_tessc(
        compiler,
        &boot_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}",
        output_text(&boot_build)
    );
    let ref_tlb = fs::read(ref_dir.join("outer/src/outer.tlb")).expect("reference tlb");
    let boot_tlb = fs::read(boot_dir.join("outer/src/outer.tlb")).expect("bootstrap tlb");
    assert_eq!(
        ref_tlb, boot_tlb,
        "bootstrap static `.tlb` dependency archive must match the reference byte for byte"
    );
    let archive = tlb::unpack_tlb(&boot_tlb).expect("unpack bootstrap tlb");
    assert!(archive.entry("src/deps/dep/dep.tess").is_some());
    assert_eq!(archive.meta.deps[0].export, "static");
    assert_eq!(archive.meta.deps[0].entry, "src/deps/dep/dep.tess");

    // Missing `export` on an imported dependency reports E9008.
    let missing = temp_project("boot-missing-export");
    write_dep_manifest(&missing, "source", None);
    let rejected = bootstrap_tessc(
        compiler,
        &missing,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(!rejected.status.success(), "missing export must fail");
    assert!(
        output_text(&rejected).contains("E9008"),
        "expected E9008: {}",
        output_text(&rejected)
    );
    assert!(
        !missing.join("outer/src/outer.tlb").exists(),
        "failed build must not leave a partial `.tlb`"
    );
}

// ---------------------------------------------------------------------------
// v0.6.14: `[lib] root` standalone builds resolve `[plugins.<alias>]` deps
// ---------------------------------------------------------------------------

fn libdeps_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("libdeps")
}

fn temp_libdeps_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v0614-plugin-libdeps-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(&libdeps_fixture(), &dir);
    dir
}

/// Manifest used only to build the dependency `.tlb` for the `tlb` cases.
fn write_lib_dep_builder_manifest(dir: &Path) {
    let text = "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n\
         [build]\nplugin-mode = \"dynamic\"\n\n\
         [plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\n";
    fs::write(dir.join("tess.toml"), text).expect("write manifest");
}

fn write_lib_deps_manifest(dir: &Path, dep_kind: &str, export: Option<&str>) {
    let export_line = match export {
        Some(mode) => format!("export = \"{mode}\"\n"),
        None => String::new(),
    };
    let dep_section = match dep_kind {
        "tlb" => format!(
            "[plugins.dep]\ntlb = \"dep/src/dep.tlb\"\n{export_line}"
        ),
        _ => format!(
            "[plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\n{export_line}"
        ),
    };
    let text = format!(
        "[package]\nname = \"outer_lib\"\nversion = \"0.3.0\"\n\n\
         [lib]\nkind = \"cdylib\"\nroot = \"outer/src/outer.tess\"\nabi = \"c\"\nabi-version = 1\n\n\
         [lib.exports]\ndoubled_sum = {{ symbol = \"tess_outer_lib_doubled_sum\" }}\n\
         tag = {{ symbol = \"tess_outer_lib_tag\" }}\n\n\
         [build]\nplugin-mode = \"dynamic\"\n\n\
         {dep_section}\n\
         [plugins.outer_lib]\ntlb = \"dist/outer_lib.0.3.0.tlb\"\n"
    );
    fs::write(dir.join("tess.toml"), text).expect("write manifest");
}

#[test]
fn lib_root_standalone_build_merges_static_dependency() {
    if !native_backend_available() {
        return;
    }
    // Source dependency: the multi-file dependency source is merged under
    // `src/deps/dep/` and its sibling imports are packaged too.
    let dir = temp_libdeps_project("static-source");
    let build = tessrc(&dir, &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"]);
    assert!(
        build.status.success(),
        "lib-root standalone build failed: {}",
        output_text(&build)
    );
    let tlb_path = dir.join("outer/src/outer.tlb");
    let first = fs::read(&tlb_path).expect("outer tlb");
    let archive = tlb::unpack_tlb(&first).expect("unpack outer tlb");
    assert_eq!(archive.meta.alias, "outer_lib");
    assert_eq!(archive.meta.entry, "src/outer.tess");
    assert!(archive.entry("src/outer.tess").is_some());
    assert!(archive.entry("src/deps/dep/dep.tess").is_some());
    assert!(
        archive.entry("src/deps/dep/helper.tess").is_some(),
        "dependency sibling source missing: {:?}",
        archive.meta.files
    );
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].alias, "dep");
    assert_eq!(archive.meta.deps[0].export, "static");
    assert_eq!(archive.meta.deps[0].entry, "src/deps/dep/dep.tess");

    let again = tessrc(&dir, &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"]);
    assert!(again.status.success(), "second build failed");
    assert_eq!(
        first,
        fs::read(&tlb_path).expect("second tlb"),
        "lib-root standalone tlb must be deterministic"
    );

    // `.tlb` dependency: extract the multi-file archive and merge it.
    let dir = temp_libdeps_project("static-tlb");
    write_lib_dep_builder_manifest(&dir);
    let dep = tessrc(&dir, &["build", "--plugin-mode=dynamic", "dep/src/dep.tess"]);
    assert!(
        dep.status.success(),
        "dep tlb build failed: {}",
        output_text(&dep)
    );
    write_lib_deps_manifest(&dir, "tlb", Some("static"));
    let build = tessrc(&dir, &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"]);
    assert!(
        build.status.success(),
        "lib-root tlb dependency build failed: {}",
        output_text(&build)
    );
    let archive = tlb::unpack_tlb(&fs::read(dir.join("outer/src/outer.tlb")).expect("outer tlb"))
        .expect("unpack outer tlb");
    assert!(archive.entry("src/deps/dep/dep.tess").is_some());
    assert!(
        archive.entry("src/deps/dep/helper.tess").is_some(),
        "tlb dependency sibling source missing: {:?}",
        archive.meta.files
    );
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].export, "static");
}

#[test]
fn lib_root_standalone_build_embeds_dynamic_dependency() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_libdeps_project("dynamic-source");
    write_lib_deps_manifest(&dir, "source", Some("dynamic"));
    let build = tessrc(&dir, &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"]);
    assert!(
        build.status.success(),
        "lib-root dynamic dependency build failed: {}",
        output_text(&build)
    );
    let archive = tlb::unpack_tlb(&fs::read(dir.join("outer/src/outer.tlb")).expect("outer tlb"))
        .expect("unpack outer tlb");
    assert!(archive.entry("deps/dep/plugin.mb").is_some());
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert!(archive.entry("bridge.s").is_some());
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].alias, "dep");
    assert_eq!(archive.meta.deps[0].export, "dynamic");
    assert_eq!(archive.meta.deps[0].entry, "");

    // Missing `export` on an imported dependency reports E9008 and leaves no
    // partial `.tlb`.
    let missing = temp_libdeps_project("missing-export");
    write_lib_deps_manifest(&missing, "source", None);
    let rejected = tessrc(
        &missing,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(!rejected.status.success(), "missing export must fail");
    assert!(
        output_text(&rejected).contains("E9008"),
        "expected E9008: {}",
        output_text(&rejected)
    );
    assert!(
        !missing.join("outer/src/outer.tlb").exists(),
        "failed build must not leave a partial `.tlb`"
    );
}

#[test]
fn lib_root_standalone_static_mode_builds_same_tlb() {
    if !native_backend_available() {
        return;
    }
    // v0.6.22: `[lib] root` standalone builds accept `--plugin-mode=static`
    // and produce the same archive as dynamic builds when every dependency is
    // exported statically.
    let dir = temp_libdeps_project("static-mode");
    let dynamic_build = tessrc(
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        dynamic_build.status.success(),
        "lib-root dynamic standalone build failed: {}",
        output_text(&dynamic_build)
    );
    let dynamic_tlb = fs::read(dir.join("outer/src/outer.tlb")).expect("dynamic tlb");
    let static_build = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "outer/src/outer.tess"],
    );
    assert!(
        static_build.status.success(),
        "lib-root static standalone build failed: {}",
        output_text(&static_build)
    );
    let static_tlb = fs::read(dir.join("outer/src/outer.tlb")).expect("static tlb");
    assert_eq!(
        static_tlb, dynamic_tlb,
        "static standalone tlb must match the dynamic archive"
    );

    // A dependency declared `export = "dynamic"` is rejected under static
    // mode with an E4020 hint and leaves no partial `.tlb`.
    let dir = temp_libdeps_project("static-mode-dynamic-dep");
    write_lib_deps_manifest(&dir, "source", Some("dynamic"));
    let rejected = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "outer/src/outer.tess"],
    );
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "expected exit 2: {}",
        output_text(&rejected)
    );
    let text = output_text(&rejected);
    assert!(text.contains("E4020"), "expected E4020: {text}");
    assert!(
        text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {text}"
    );
    assert!(
        !dir.join("outer/src/outer.tlb").exists(),
        "failed build must not leave a partial `.tlb`"
    );
}

#[test]
fn bootstrap_lib_root_dependency_matches_reference() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_lib_root_dependency_matches_reference: memory budget");
        return;
    };
    if !native_backend_available() {
        return;
    }
    // Static source dependency.
    let ref_dir = temp_libdeps_project("boot-lib-static-ref");
    let boot_dir = temp_libdeps_project("boot-lib-static");
    let ref_build = tessrc(
        &ref_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_build.status.success(),
        "reference build failed: {}",
        output_text(&ref_build)
    );
    let boot_build = bootstrap_tessc(
        compiler,
        &boot_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}",
        output_text(&boot_build)
    );
    let ref_tlb = fs::read(ref_dir.join("outer/src/outer.tlb")).expect("reference tlb");
    let boot_tlb = fs::read(boot_dir.join("outer/src/outer.tlb")).expect("bootstrap tlb");
    assert_eq!(
        ref_tlb, boot_tlb,
        "bootstrap lib-root static dependency `.tlb` must match the reference byte for byte"
    );
    let archive = tlb::unpack_tlb(&boot_tlb).expect("unpack bootstrap tlb");
    assert!(archive.entry("src/deps/dep/dep.tess").is_some());
    assert!(archive.entry("src/deps/dep/helper.tess").is_some());
    assert_eq!(archive.meta.deps[0].export, "static");

    // v0.6.22: static-mode `[lib] root` standalone builds mirror the
    // reference and match the dynamic archive.
    for (dir, is_boot) in [(&ref_dir, false), (&boot_dir, true)] {
        let output = if is_boot {
            bootstrap_tessc(
                compiler,
                dir,
                &["build", "--plugin-mode=static", "outer/src/outer.tess"],
            )
        } else {
            tessrc(
                dir,
                &["build", "--plugin-mode=static", "outer/src/outer.tess"],
            )
        };
        assert!(
            output.status.success(),
            "static lib-root build failed: {}",
            output_text(&output)
        );
        assert_eq!(
            fs::read(dir.join("outer/src/outer.tlb")).expect("static tlb"),
            ref_tlb,
            "static lib-root `.tlb` must match the dynamic reference archive"
        );
    }

    // Static `.tlb` dependency (multi-file archive).
    let ref_tlb_dir = temp_libdeps_project("boot-lib-tlb-ref");
    let boot_tlb_dir = temp_libdeps_project("boot-lib-tlb");
    for dir in [&ref_tlb_dir, &boot_tlb_dir] {
        write_lib_dep_builder_manifest(dir);
        let dep_build = tessrc(dir, &["build", "--plugin-mode=dynamic", "dep/src/dep.tess"]);
        assert!(
            dep_build.status.success(),
            "dep tlb build failed: {}",
            output_text(&dep_build)
        );
        write_lib_deps_manifest(dir, "tlb", Some("static"));
    }
    let ref_outer = tessrc(
        &ref_tlb_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_outer.status.success(),
        "reference outer build failed: {}",
        output_text(&ref_outer)
    );
    let boot_outer = bootstrap_tessc(
        compiler,
        &boot_tlb_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_outer.status.success(),
        "bootstrap outer build failed: {}",
        output_text(&boot_outer)
    );
    assert_eq!(
        fs::read(ref_tlb_dir.join("outer/src/outer.tlb")).expect("reference tlb"),
        fs::read(boot_tlb_dir.join("outer/src/outer.tlb")).expect("bootstrap tlb"),
        "bootstrap lib-root `.tlb` dependency archive must match the reference byte for byte"
    );

    // Dynamic source dependency.
    let ref_dyn_dir = temp_libdeps_project("boot-lib-dyn-ref");
    let boot_dyn_dir = temp_libdeps_project("boot-lib-dyn");
    write_lib_deps_manifest(&ref_dyn_dir, "source", Some("dynamic"));
    write_lib_deps_manifest(&boot_dyn_dir, "source", Some("dynamic"));
    let ref_dyn = tessrc(
        &ref_dyn_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        ref_dyn.status.success(),
        "reference dynamic build failed: {}",
        output_text(&ref_dyn)
    );
    let boot_dyn = bootstrap_tessc(
        compiler,
        &boot_dyn_dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        boot_dyn.status.success(),
        "bootstrap dynamic build failed: {}",
        output_text(&boot_dyn)
    );
    let ref_archive =
        tlb::unpack_tlb(&fs::read(ref_dyn_dir.join("outer/src/outer.tlb")).expect("reference tlb"))
            .expect("unpack reference tlb");
    let archive =
        tlb::unpack_tlb(&fs::read(boot_dyn_dir.join("outer/src/outer.tlb")).expect("bootstrap tlb"))
            .expect("unpack bootstrap tlb");
    assert!(archive.entry("deps/dep/plugin.mb").is_some());
    assert!(archive.entry("deps/dep/dep.tessabi.json").is_some());
    assert!(archive.entry("bridge.s").is_some());
    assert_eq!(
        archive.entry("deps/dep/plugin.mb"),
        ref_archive.entry("deps/dep/plugin.mb")
    );
    assert_eq!(
        archive.entry("deps/dep/dep.tessabi.json"),
        ref_archive.entry("deps/dep/dep.tessabi.json")
    );
    assert_eq!(archive.meta.deps.len(), 1);
    assert_eq!(archive.meta.deps[0].export, "dynamic");

    // v0.6.22: static mode rejects the dynamic dependency with E4020.
    let rejected = bootstrap_tessc(
        compiler,
        &boot_dyn_dir,
        &["build", "--plugin-mode=static", "outer/src/outer.tess"],
    );
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "expected exit 2: {}",
        output_text(&rejected)
    );
    let rejected_text = output_text(&rejected);
    assert!(
        rejected_text.contains("E4020"),
        "expected E4020: {rejected_text}"
    );
    assert!(
        rejected_text.contains("--plugin-mode=dynamic"),
        "expected dynamic-mode hint: {rejected_text}"
    );
}

/// v0.6.15: the self-hosted bootstrap compiler's host static path must
/// register the dependencies embedded in a consumed `.tlb` archive (mirrors
/// Rust `host_static_consumes_tlb_with_merged_dependency`).
#[test]
fn bootstrap_host_static_consumes_tlb_with_merged_dependency() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!(
            "skipped bootstrap_host_static_consumes_tlb_with_merged_dependency: memory budget"
        );
        return;
    };
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("boot-host-static");
    let outer_build = bootstrap_tessc(
        compiler,
        &dir,
        &["build", "--plugin-mode=dynamic", "outer/src/outer.tess"],
    );
    assert!(
        outer_build.status.success(),
        "bootstrap outer build failed: {}",
        output_text(&outer_build)
    );
    rewrite_manifest(
        &dir,
        "[plugins.dep]\nabi = \"dep.tessabi.json\"\nsource = \"dep/src/dep.tess\"\nexport = \"static\"\n\n[plugins.outer]\nabi = \"outer.tessabi.json\"\nsource = \"outer/src/outer.tess\"",
        "[plugins.outer]\ntlb = \"outer/src/outer.tlb\"",
    );
    let host = bootstrap_tessc(
        compiler,
        &dir,
        &["build", "--plugin-mode=static", "host/src/main.tess", "-o", "host/app.exe"],
    );
    assert!(
        host.status.success(),
        "bootstrap host static build failed: {}",
        output_text(&host)
    );
    let text = output_text(&host);
    assert!(
        text.contains("bundled dep "),
        "host static build must report the embedded dependency: {text}"
    );
    let run = run_host(&dir, &dir.join("host/app.exe"));
    assert!(run.status.success(), "run failed: {}", output_text(&run));
    assert!(
        output_text(&run).contains("10 dep"),
        "stdout: {}",
        output_text(&run)
    );
}
