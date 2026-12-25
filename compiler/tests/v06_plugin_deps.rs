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
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::tlb;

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

    // Standalone plugin library static builds already fail closed.
    let dir = temp_project("standalone-static-subject");
    rewrite_manifest(&dir, "export = \"static\"", "export = \"dynamic\"");
    let build = tessrc(
        &dir,
        &["build", "--plugin-mode=static", "outer/src/outer.tess"],
    );
    assert!(!build.status.success(), "standalone static build must fail");
    assert!(
        output_text(&build).contains("E4020"),
        "expected E4020: {}",
        output_text(&build)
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
