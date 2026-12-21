//! M22I integration tests: static `abi verify --library` without a C compiler.
//!
//! Builds the `math` cdylib fixture through the MIR backend and `tess-link
//! --shared`, then cross-checks it against the generated `.tessabi.json` by
//! reading the ELF image (no `dlopen`, no clang/cc).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::abi;
use tessrc::codegen::{self, CodegenOptions};
use tessrc::obj::elf::{self, DynamicImage};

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
        std::env::temp_dir().join(format!("tess-m22i-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Build the `math` cdylib and return `(library, manifest_json)`.
fn build_math(dist_dir: &Path) -> (PathBuf, String) {
    let root = fixture("math");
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
    (lib, artifacts.manifest_json)
}

fn run_verify(manifest: &Path, library: &Path) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("abi")
        .arg("verify")
        .arg(manifest)
        .arg("--library")
        .arg(library)
        .env("PATH", "")
        .env("TESS_CC", "/nonexistent/cc")
        .env("TESS_AS", "/nonexistent/as")
        .output()
        .expect("run tessrc");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn static_verify_matches_manifest_without_c_compiler() {
    let dir = temp_dir("ok");
    let (library, manifest_json) = build_math(&dir);
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &manifest_json).expect("write manifest");

    let (code, stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.starts_with("ok: library abiVersion=1 hash=fnv1a64:"));
    assert!(stdout.contains("exports=7"), "stdout={stdout}");
    assert!(stderr.is_empty(), "stderr={stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_dynamic_reports_exports_and_needed_libraries() {
    let dir = temp_dir("read");
    let (library, _manifest) = build_math(&dir);
    let bytes = fs::read(&library).expect("read library");
    let image = elf::read_dynamic(&bytes).expect("read dynamic image");

    for name in ["tess_abi_version", "tess_abi_info"] {
        let export = image
            .export(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert_eq!(export.kind, 2, "{name} is not STT_FUNC");
    }
    assert!(image.export("tess_math_add").is_some());
    assert!(image.needed.iter().any(|name| name == "libc.so.6"));
    assert!(image.section(".dynsym").is_some());
    assert!(image.section(".rodata").is_some());
    assert!(image.section(".dynstr").is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hash_mismatch_is_rejected() {
    let dir = temp_dir("hash");
    let (library, manifest_json) = build_math(&dir);
    let contract = abi::parse_contract_json(&manifest_json).expect("contract");
    let tampered = manifest_json.replace(&contract.hash, "fnv1a64:0000000000000000");
    assert_ne!(tampered, manifest_json, "hash replacement failed");
    let manifest = dir.join("tampered.json");
    fs::write(&manifest, tampered).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: library ABI info does not match the manifest"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn abi_version_mismatch_is_rejected() {
    let dir = temp_dir("version");
    let (library, manifest_json) = build_math(&dir);
    let tampered = manifest_json.replacen("\"abiVersion\": 1", "\"abiVersion\": 2", 1);
    assert_ne!(tampered, manifest_json, "abiVersion replacement failed");
    let manifest = dir.join("tampered.json");
    fs::write(&manifest, tampered).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: ABI version mismatch: manifest 2, library 1"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_export_symbol_is_rejected() {
    let dir = temp_dir("symbol");
    let (library, manifest_json) = build_math(&dir);
    let tampered = manifest_json.replacen(
        "\"symbol\": \"tess_math_add\"",
        "\"symbol\": \"tess_math_missing\"",
        1,
    );
    assert_ne!(tampered, manifest_json, "symbol replacement failed");
    let manifest = dir.join("tampered.json");
    fs::write(&manifest, tampered).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: library does not export `tess_math_missing`"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_elf_library_is_a_toolchain_error() {
    let dir = temp_dir("nonelf");
    let (library, _manifest) = build_math(&dir);
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, _manifest).expect("write manifest");
    let bogus = dir.join("bogus.bin");
    fs::write(&bogus, b"not an elf image").expect("write bogus");

    let (code, _stdout, stderr) = run_verify(&manifest, &bogus);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: cannot inspect"),
        "stderr={stderr}"
    );
    assert!(stderr.contains("not an ELF file"), "stderr={stderr}");
    assert!(library.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_library_is_a_toolchain_error() {
    let dir = temp_dir("truncated");
    let (library, manifest_json) = build_math(&dir);
    let bytes = fs::read(&library).expect("read library");
    let truncated = dir.join("truncated.so");
    fs::write(&truncated, &bytes[..16]).expect("write truncated");
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, manifest_json).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &truncated);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: cannot inspect"),
        "stderr={stderr}"
    );
    assert!(stderr.contains("truncated ELF header"), "stderr={stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_abi_symbols_fail_statically() {
    let dir = temp_dir("symbols");
    let (_library, manifest_json) = build_math(&dir);
    let contract = abi::parse_contract_json(&manifest_json).expect("contract");
    let image = DynamicImage {
        needed: Vec::new(),
        sections: Vec::new(),
        exports: Vec::new(),
    };
    let outcome = abi::verify_contract_in_image(&contract, &image);
    assert!(!outcome.ok);
    assert_eq!(
        outcome.message,
        "library does not export tess_abi_version/tess_abi_info"
    );

    let _ = fs::remove_dir_all(&dir);
}
