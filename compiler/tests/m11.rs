//! M11 integration tests: cdylib code generation, export visibility, C
//! consumption, ownership, errors and the panic boundary.
//!
//! Tests are skipped (not failed) when clang is unavailable.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::abi;
use tessc::codegen::{self, CodegenOptions};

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
    let (outcome, table) = tessc::check_source_typed(&source);
    assert!(!tessc::has_errors(&outcome), "source errors");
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
        &artifacts.export_c,
        &artifacts.info_c,
    )
    .expect("build shared library");

    Built {
        dist: dir.to_path_buf(),
        lib,
    }
}

#[test]
fn c_consumer_round_trip_and_panic_boundary() {
    let Some(clang) = codegen::find_clang() else {
        eprintln!("skipping: clang not available");
        return;
    };
    let dir = temp_dir("consumer");
    let built = build_lib("math", &dir);
    let lib_dir = built.lib.parent().expect("lib dir");
    let consumer = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cdylib_consumer.c");
    let exe = lib_dir.join("consumer.exe");
    let output = Command::new(&clang)
        .arg("-I")
        .arg(lib_dir)
        .arg("-o")
        .arg(&exe)
        .arg(&consumer)
        .arg(built.lib.with_extension("lib"))
        .output()
        .expect("run clang");
    assert!(
        output.status.success(),
        "consumer compile failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe)
        .current_dir(lib_dir)
        .output()
        .expect("run consumer");
    assert!(
        run.status.success(),
        "consumer failed with {:?}\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&built.dist);
}

#[test]
fn exports_are_limited_to_manifest_and_abi_symbols() {
    let Some(readobj) = find_llvm_tool("llvm-readobj") else {
        eprintln!("skipping: llvm-readobj not available");
        return;
    };
    let dir = temp_dir("symbols");
    let built = build_lib("math", &dir);
    let output = Command::new(&readobj)
        .arg("--coff-exports")
        .arg(&built.lib)
        .output()
        .expect("run llvm-readobj");
    let text = String::from_utf8_lossy(&output.stdout);
    let names: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Name: "))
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
            allowed.contains(name),
            "unexpected exported symbol `{name}`; all: {names:?}"
        );
    }
    assert!(names.contains(&"tess_math_add"));
    let _ = fs::remove_dir_all(&built.dist);
}

#[test]
fn struct_and_slice_consumer() {
    let Some(clang) = codegen::find_clang() else {
        eprintln!("skipping: clang not available");
        return;
    };
    let dir = temp_dir("struct");
    let built = build_lib("point", &dir);
    let lib_dir = built.lib.parent().expect("lib dir");
    let consumer = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cdylib_consumer_struct.c");
    let exe = lib_dir.join("consumer_struct.exe");
    let output = Command::new(&clang)
        .arg("-I")
        .arg(lib_dir)
        .arg("-o")
        .arg(&exe)
        .arg(&consumer)
        .arg(built.lib.with_extension("lib"))
        .output()
        .expect("run clang");
    assert!(
        output.status.success(),
        "struct consumer compile failed:
{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe)
        .current_dir(lib_dir)
        .output()
        .expect("run consumer");
    assert!(
        run.status.success(),
        "struct consumer failed with {:?}",
        run.status.code()
    );
    let _ = fs::remove_dir_all(&built.dist);
}

#[test]
fn python_ctypes_consumer_round_trip() {
    let Some(_clang) = codegen::find_clang() else {
        eprintln!("skipping: clang not available");
        return;
    };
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

fn find_llvm_tool(name: &str) -> Option<PathBuf> {
    for var in ["TESS_LLVM_PREFIX", "LLVM_SYS_231_PREFIX"] {
        if let Some(prefix) = std::env::var_os(var) {
            let candidate = PathBuf::from(prefix)
                .join("bin")
                .join(format!("{name}.exe"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let default = PathBuf::from(r"C:\Program Files\LLVM\bin").join(format!("{name}.exe"));
    if default.is_file() {
        return Some(default);
    }
    None
}
