//! M22G integration tests: self-hosted Linux cdylib code generation.
//!
//! Builds the `math` / `point` cdylib fixtures through the MIR backend and
//! `tess-link --shared`, then loads the resulting `.so` from a Python ctypes
//! probe (v0.5 M24 removed the C consumer). The no-C-compiler baseline is
//! therefore gone; Python is skipped explicitly when unavailable.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::abi;
use tessrc::codegen::{self, CodegenOptions};

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cdylib")
        .join(relative)
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22g-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Build `fixture(name)` into `dist_dir` and return the `.so` path.
fn build_cdylib(name: &str, dist_dir: &Path) -> PathBuf {
    let root = fixture(name);
    let manifest_path = root.join("tess.toml");
    let manifest_source = fs::read_to_string(&manifest_path).expect("read manifest");
    let manifest_file = manifest_path.to_string_lossy().to_string();
    let (manifest, diagnostics) = abi::parse_manifest(&manifest_source, &manifest_file);
    assert!(diagnostics.is_empty(), "manifest: {diagnostics:?}");
    let manifest = manifest.expect("manifest");
    let lib_section = manifest.lib.clone().expect("lib section");
    let source_path = abi::root_path(&root, &lib_section).expect("root");
    let source = fs::read_to_string(&source_path).expect("read source");
    let (outcome, table) = tessrc::check_source_typed(&source);
    assert!(
        !tessrc::has_errors(&outcome),
        "source errors: {:?}",
        outcome.diagnostics
    );
    let (exports, structs, ffi_diagnostics) = abi::validate_lib(
        &manifest,
        &outcome.program,
        &manifest_file,
        &manifest_source,
        &source_path.to_string_lossy(),
        &source,
    );
    assert!(
        ffi_diagnostics.is_empty(),
        "FFI diagnostics: {ffi_diagnostics:?}"
    );
    let artifacts = abi::generate_artifacts(&manifest, exports, structs);
    let package_dir = dist_dir.join(&artifacts.package_name);
    fs::create_dir_all(&package_dir).expect("package dir");
    let lib = package_dir.join(format!("{}.so", artifacts.package_name));
    let options = CodegenOptions {
        source_file: source_path.to_string_lossy().to_string(),
        cdylib: true,
        ..CodegenOptions::default()
    };
    codegen::build_shared_library_typed_with(
        &outcome.program,
        &table,
        &source_path,
        &lib,
        false,
        &options,
        &artifacts,
    )
    .expect("build shared library");
    lib
}

fn find_python() -> Option<String> {
    for name in ["python", "python3"] {
        if let Ok(output) = Command::new(name).arg("--version").output() {
            if output.status.success() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Run the Python ctypes probe; returns false when Python is unavailable.
fn run_probe(mode: &str, lib: &Path) -> bool {
    let Some(python) = find_python() else {
        eprintln!("skipping: python not available");
        return false;
    };
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cdylib_probe.py");
    let run = Command::new(&python)
        .arg(&script)
        .arg(mode)
        .arg(lib)
        .output()
        .expect("run python cdylib probe");
    assert!(
        run.status.success(),
        "probe failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    true
}

#[test]
fn exports_run_through_a_python_consumer_and_hide_internals() {
    let dir = temp_dir("math");
    let lib = build_cdylib("math", &dir);
    let _ = run_probe("math", &lib);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn struct_and_slice_exports_run_through_a_python_consumer() {
    let dir = temp_dir("point");
    let lib = build_cdylib("point", &dir);
    let _ = run_probe("point", &lib);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cdylib_build_is_deterministic() {
    let first = temp_dir("det-a");
    let second = temp_dir("det-b");
    let lib_a = build_cdylib("math", &first);
    let lib_b = build_cdylib("math", &second);
    let bytes_a = fs::read(&lib_a).expect("read a");
    let bytes_b = fs::read(&lib_b).expect("read b");
    assert_eq!(bytes_a, bytes_b, "two builds differ");
    let _ = fs::remove_dir_all(&first);
    let _ = fs::remove_dir_all(&second);
}

/// The library path must not invoke `as`, `cc` or clang: build through the CLI
/// with an empty PATH and compare against the normal build.
#[test]
fn cdylib_build_needs_no_external_toolchain() {
    let source_root = fixture("math");
    let work = temp_dir("pathless");
    copy_tree(&source_root, &work);
    let tessrc = env!("CARGO_BIN_EXE_tessrc");
    let output = Command::new(tessrc)
        .arg("build")
        .arg("--lib")
        .arg("--manifest")
        .arg(work.join("tess.toml"))
        .arg("-o")
        .arg(work.join("dist"))
        .env_clear()
        .env("PATH", "/nonexistent")
        .output()
        .expect("run tessrc");
    assert!(
        output.status.success(),
        "pathless cdylib build failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lib = work.join("dist").join("math").join("math.so");
    let normal_dir = temp_dir("pathless-ref");
    let reference = build_cdylib("math", &normal_dir);
    let pathless = fs::read(&lib).expect("read pathless");
    let reference_bytes = fs::read(&reference).expect("read reference");
    assert_eq!(
        pathless, reference_bytes,
        "pathless build differs from the normal build"
    );
    let _ = fs::remove_dir_all(&work);
    let _ = fs::remove_dir_all(&normal_dir);
}

fn copy_tree(source: &Path, target: &Path) {
    for entry in fs::read_dir(source).expect("read fixture dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            fs::create_dir_all(&destination).expect("create dir");
            copy_tree(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy file");
        }
    }
}
