//! M22N integration tests: static PE32+ export-table reading and the Windows
//! path of `abi verify --library`.
//!
//! The tests generate the `math` cdylib manifest, synthesize a PE32+ DLL with
//! the self-hosted assembler and `tess-link --shared` (an embedded ABI
//! manifest in `.rdata` plus the exported symbols in `.text`), then inspect it
//! with `tessrc::obj::pe::read_dynamic` and the `tessrc abi verify --library`
//! driver. Nothing is loaded or executed and no C compiler is involved.

#![cfg(target_arch = "x86_64")]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::abi;
use tessrc::asm;
use tessrc::link::{self, LinkOptions};
use tessrc::obj::pe;
use tessrc::obj::ObjectFormat;

const TARGET: &str = "x86_64-pc-windows-msvc";

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22n-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cdylib")
        .join("math")
}

/// Generate the `math` cdylib contract without invoking the backend.
fn build_artifacts() -> abi::AbiArtifacts {
    let root = fixture_root();
    let manifest_path = root.join("tess.toml");
    let manifest_source = fs::read_to_string(&manifest_path).expect("read manifest");
    let manifest_file = manifest_path.to_string_lossy().to_string();
    let (manifest, diagnostics) = abi::parse_manifest(&manifest_source, &manifest_file);
    assert!(diagnostics.is_empty(), "manifest: {diagnostics:?}");
    let manifest = manifest.expect("manifest");
    let lib_section = manifest.lib.clone().expect("lib section");
    let source_path = abi::root_path(&root, &lib_section).expect("root");
    let source = fs::read_to_string(&source_path).expect("read source");
    let (outcome, _table) = tessrc::check_source_typed(&source);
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
    abi::generate_artifacts(&manifest, exports, structs)
}

fn symbols(artifacts: &abi::AbiArtifacts) -> BTreeSet<String> {
    let mut symbols = BTreeSet::from(["tess_abi_version".to_string(), "tess_abi_info".to_string()]);
    for export in &artifacts.exports {
        symbols.insert(export.symbol.clone());
    }
    symbols
}

fn manifest_bytes(manifest_json: &str) -> String {
    let mut out = String::new();
    for (index, byte) in manifest_json.as_bytes().iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&byte.to_string());
    }
    out
}

/// Assemble and link a PE32+ DLL carrying the manifest in `.rdata`.
fn build_dll(
    dir: &Path,
    file_name: &str,
    artifacts: &abi::AbiArtifacts,
    embedded_manifest: &str,
    omit: Option<&str>,
) -> PathBuf {
    let mut assembly = String::from(".text\n");
    for symbol in symbols(artifacts) {
        if Some(symbol.as_str()) == omit {
            continue;
        }
        assembly.push_str(&format!(
            ".globl {symbol}\n.type {symbol}, @function\n{symbol}:\n\txorl %eax, %eax\n\tret\n"
        ));
    }
    assembly.push_str("\t.section .rodata\n.Ltess_abi_info_json:\n\t.byte ");
    assembly.push_str(&manifest_bytes(embedded_manifest));
    assembly.push('\n');

    let object = asm::assemble(&assembly, ObjectFormat::CoffX64)
        .expect("assemble COFF object")
        .write()
        .expect("write COFF object");
    let object_path = dir.join("math.obj");
    fs::write(&object_path, object).expect("write object");
    let library = dir.join(file_name);
    link::link(&LinkOptions {
        inputs: vec![object_path],
        output: library.clone(),
        target: TARGET.to_string(),
        entry: None,
        print_map: false,
        shared: true,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("link DLL");
    library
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

fn replace_hash(manifest: &str) -> String {
    let needle = "\"hash\": \"";
    let start = manifest.find(needle).expect("hash field") + needle.len();
    let end = start + manifest[start..].find('"').expect("hash value");
    let zeros = "0".repeat(end - start);
    format!("{}{}{}", &manifest[..start], zeros, &manifest[end..])
}

fn replace_abi_version(manifest: &str, value: i32) -> String {
    let needle = "\"abiVersion\": ";
    let start = manifest.find(needle).expect("abiVersion field") + needle.len();
    let end = start
        + manifest[start..]
            .find(|ch: char| ch == ',' || ch == '\n')
            .expect("abiVersion value");
    format!("{}{}{}", &manifest[..start], value, &manifest[end..])
}

#[test]
fn read_pe_reports_sorted_exports_and_dll_name() {
    let dir = temp_dir("read");
    let artifacts = build_artifacts();
    let library = build_dll(&dir, "math.dll", &artifacts, &artifacts.manifest_json, None);
    let bytes = fs::read(&library).expect("read DLL");
    let image = pe::read_dynamic(&bytes).expect("read PE image");

    assert_eq!(image.dll_name(), Some("math.dll"));
    assert!(image.section(".text").expect(".text").executable());
    let rdata = image.section(".rdata").expect(".rdata");
    assert!(
        rdata
            .data
            .windows(12)
            .any(|window| window == b"\"tess-abi/1\""),
        "manifest is not embedded in .rdata"
    );

    let names: Vec<&str> = image
        .exports()
        .iter()
        .map(|export| export.name.as_str())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "exports are not name-sorted");

    for (index, export) in image.exports().iter().enumerate() {
        assert_eq!(export.ordinal, index as u32 + 1, "{} ordinal", export.name);
        assert!(
            export.function,
            "{} is not in an executable section",
            export.name
        );
    }
    for name in ["tess_abi_version", "tess_abi_info", "tess_math_add"] {
        assert!(image.export(name).is_some(), "missing export {name}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn static_verify_matches_manifest_without_c_compiler() {
    let dir = temp_dir("ok");
    let artifacts = build_artifacts();
    let library = build_dll(&dir, "math.dll", &artifacts, &artifacts.manifest_json, None);
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");

    let (code, stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.starts_with("ok: library abiVersion=1 hash=fnv1a64:"));
    assert!(stdout.contains("exports=7"), "stdout={stdout}");
    assert!(stderr.is_empty(), "stderr={stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hash_mismatch_is_rejected() {
    let dir = temp_dir("hash");
    let artifacts = build_artifacts();
    let tampered = replace_hash(&artifacts.manifest_json);
    let library = build_dll(&dir, "math.dll", &artifacts, &tampered, None);
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");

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
    let artifacts = build_artifacts();
    let tampered = replace_abi_version(&artifacts.manifest_json, 2);
    let library = build_dll(&dir, "math.dll", &artifacts, &tampered, None);
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: ABI version mismatch: manifest 1, library 2"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_export_symbol_is_rejected() {
    let dir = temp_dir("missing");
    let artifacts = build_artifacts();
    let library = build_dll(
        &dir,
        "math.dll",
        &artifacts,
        &artifacts.manifest_json,
        Some("tess_math_add"),
    );
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: library does not export `tess_math_add`"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_pe_library_is_a_toolchain_error() {
    let dir = temp_dir("nonpe");
    let artifacts = build_artifacts();
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");
    let library = dir.join("math.dll");
    fs::write(&library, b"not a shared object").expect("write junk");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: cannot inspect"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_pe_is_a_toolchain_error() {
    let dir = temp_dir("truncated");
    let artifacts = build_artifacts();
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");
    let library = dir.join("math.dll");
    fs::write(&library, b"MZ").expect("write truncated PE");

    let (code, _stdout, stderr) = run_verify(&manifest, &library);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: cannot inspect") && stderr.contains("truncated PE header"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn executable_image_is_not_a_library() {
    let dir = temp_dir("exe");
    let artifacts = build_artifacts();
    let assembly = "\t.text\n\t.globl _start\n_start:\n\txorl %eax, %eax\n\tret\n";
    let object = asm::assemble(assembly, ObjectFormat::CoffX64)
        .expect("assemble COFF object")
        .write()
        .expect("write COFF object");
    let object_path = dir.join("app.obj");
    fs::write(&object_path, object).expect("write object");
    let image = dir.join("app.exe");
    link::link(&LinkOptions {
        inputs: vec![object_path],
        output: image.clone(),
        target: TARGET.to_string(),
        entry: Some("_start".to_string()),
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("link executable");
    let manifest = dir.join("math.tessabi.json");
    fs::write(&manifest, &artifacts.manifest_json).expect("write manifest");

    let (code, _stdout, stderr) = run_verify(&manifest, &image);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("abi verify: cannot inspect") && stderr.contains("IMAGE_FILE_DLL"),
        "stderr={stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}
