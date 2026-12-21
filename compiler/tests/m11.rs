//! M11 integration tests: cdylib code generation, export visibility, C
//! consumption, ownership, errors and the panic boundary.
//!
//! Since v0.5 M24 the consumers are Python ``ctypes`` programs and export
//! visibility is checked with the self-hosted object readers; no C compiler
//! or LLVM tool is required.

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

/// v0.5 M24: the self-hosted backend supports x86-64 Linux and Windows.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m11-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct Built {
    dist: PathBuf,
    lib: PathBuf,
}

fn build_lib(name: &str, dir: &Path) -> Built {
    let root = fixture(name);
    let manifest_path = root.join("tess.toml");
    let manifest_source = fs::read_to_string(&manifest_path).expect("read manifest");
    let manifest_file = manifest_path.to_string_lossy().to_string();
    let (manifest, diagnostics) = abi::parse_manifest(&manifest_source, &manifest_file);
    assert!(
        diagnostics.is_empty(),
        "manifest diagnostics: {diagnostics:?}"
    );
    let manifest = manifest.expect("manifest");
    let lib_section = manifest.lib.clone().expect("lib");
    let source_path = abi::root_path(&root, &lib_section).expect("root");
    let source = fs::read_to_string(&source_path).expect("source");
    let (outcome, table) = tessrc::check_source_typed(&source);
    assert!(!tessrc::has_errors(&outcome), "source errors");
    let (exports, structs, diagnostics) = abi::validate_lib(
        &manifest,
        &outcome.program,
        &manifest_file,
        &manifest_source,
        &source_path.to_string_lossy(),
        &source,
    );
    assert!(diagnostics.is_empty(), "FFI diagnostics: {diagnostics:?}");
    let artifacts = abi::generate_artifacts(&manifest, exports, structs);

    let lib_dir = dir.join(&artifacts.package_name);
    fs::create_dir_all(&lib_dir).expect("lib dir");
    fs::write(dir.join("tess_abi.h"), &artifacts.abi_header).expect("preamble");
    fs::write(lib_dir.join(&artifacts.header_file_name), &artifacts.header).expect("header");
    fs::write(
        lib_dir.join(&artifacts.manifest_file_name),
        &artifacts.manifest_json,
    )
    .expect("manifest");

    let lib = lib_dir.join(format!(
        "{}.{}",
        artifacts.package_name,
        if cfg!(windows) {
            "dll"
        } else if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        }
    ));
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

    Built {
        dist: dir.to_path_buf(),
        lib,
    }
}

#[test]
fn exports_are_limited_to_manifest_and_abi_symbols() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let dir = temp_dir("symbols");
    let built = build_lib("math", &dir);
    let bytes = fs::read(&built.lib).expect("read library");
    #[cfg(windows)]
    let names: Vec<String> = tessrc::obj::pe::read_dynamic(&bytes)
        .expect("read PE exports")
        .exports()
        .iter()
        .map(|export| export.name.clone())
        .collect();
    #[cfg(not(windows))]
    let names: Vec<String> = tessrc::obj::elf::read_dynamic(&bytes)
        .expect("read ELF exports")
        .exports
        .iter()
        .map(|export| export.name.clone())
        .collect();
    let allowed = [
        "tess_abi_array_release",
        "tess_abi_array_view",
        "tess_abi_info",
        "tess_abi_last_error",
        "tess_abi_string_release",
        "tess_abi_string_view",
        "tess_abi_version",
        "tess_math_add",
        "tess_math_always_err",
        "tess_math_always_ok",
        "tess_math_boom",
        "tess_math_greet",
        "tess_math_noop",
        "tess_math_version",
    ];
    for name in &names {
        assert!(
            allowed.contains(&name.as_str()),
            "unexpected exported symbol `{name}`; all: {names:?}"
        );
    }
    assert!(names.iter().any(|name| name == "tess_math_add"));
    let _ = fs::remove_dir_all(&built.dist);
}

#[test]
fn python_struct_and_slice_consumer() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let Some(python) = find_python() else {
        eprintln!("skipping: python not available");
        return;
    };
    let dir = temp_dir("struct");
    let built = build_lib("point", &dir);
    let consumer = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cdylib_consumer_struct.py");
    let run = Command::new(&python)
        .arg(&consumer)
        .arg(&built.lib)
        .output()
        .expect("run python struct consumer");
    assert!(
        run.status.success(),
        "python struct consumer failed with {:?}:
{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&built.dist);
}

#[test]
fn python_ctypes_consumer_round_trip() {
    if !native_backend_available() {
        eprintln!("skipping: self-hosted backend unavailable");
        return;
    }
    let Some(python) = find_python() else {
        eprintln!("skipping: python not available");
        return;
    };
    let dir = temp_dir("python");
    let built = build_lib("math", &dir);
    let consumer = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cdylib_consumer.py");
    let run = Command::new(&python)
        .arg(&consumer)
        .arg(&built.lib)
        .output()
        .expect("run python consumer");
    assert!(
        run.status.success(),
        "python consumer failed with {:?}:\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&built.dist);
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

