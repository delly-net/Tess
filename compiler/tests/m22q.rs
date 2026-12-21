//! M22Q integration tests: self-hosted Windows x64 cdylib code generation.
//!
//! Builds the `math` / `point` cdylib fixtures through the MIR backend and
//! `tess-link --shared` into PE32+ DLLs, checks the export table statically,
//! runs `tessrc abi verify --library`, and loads the DLL through kernel32
//! `LoadLibraryW`/`GetProcAddress` to call every export. The runtime call path
//! covers the Win64 view-by-reference rule (`TessStrView`/`TessSliceView`),
//! the hidden-sret `tess_abi_info`/`tess_abi_last_error` views and the
//! CRT-free panic boundary (status 1 + recorded error).

#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::abi;
use tessrc::codegen::{self, CodegenOptions};
use tessrc::obj::pe;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

/// `TessStrView` / `TessSliceView`: data pointer followed by length.
#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    data: *const u8,
    len: usize,
}

impl View {
    fn bytes(self) -> Vec<u8> {
        if self.data.is_null() || self.len == 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(self.data, self.len) }.to_vec()
    }

    fn text(self) -> String {
        String::from_utf8_lossy(&self.bytes()).to_string()
    }
}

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
        std::env::temp_dir().join(format!("tess-m22q-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Build `fixture(name)` into `dist_dir` and return `(dll, artifacts)`.
fn build_cdylib(
    name: &str,
    dist_dir: &Path,
    options: &CodegenOptions,
) -> (PathBuf, abi::AbiArtifacts) {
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
    let lib = package_dir.join(format!("{}.dll", artifacts.package_name));
    let build_options = CodegenOptions {
        source_file: source_path.to_string_lossy().to_string(),
        cdylib: true,
        ..options.clone()
    };
    codegen::build_shared_library_typed_with(
        &outcome.program,
        &table,
        &source_path,
        &lib,
        false,
        &build_options,
        &artifacts,
    )
    .expect("build DLL");
    (lib, artifacts)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn load(dll: &Path) -> *mut c_void {
    let handle = unsafe { LoadLibraryW(wide_path(dll).as_ptr()) };
    assert!(
        !handle.is_null(),
        "LoadLibraryW failed for {}",
        dll.display()
    );
    handle
}

unsafe fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
    let mut c_name = name.as_bytes().to_vec();
    c_name.push(0);
    let address = unsafe { GetProcAddress(module, c_name.as_ptr()) };
    assert!(!address.is_null(), "missing export `{name}`");
    address
}

#[test]
fn dll_structure_exports_the_contract_and_hides_internals() {
    let dir = temp_dir("structure");
    let (dll, _artifacts) = build_cdylib("math", &dir, &CodegenOptions::default());
    let bytes = fs::read(&dll).expect("read DLL");
    assert_eq!(&bytes[..2], b"MZ", "PE image expected");
    let image = pe::read_dynamic(&bytes).expect("parse PE32+ DLL");
    assert_eq!(image.dll_name(), Some("math.dll"));
    let names: Vec<&str> = image
        .exports()
        .iter()
        .map(|export| export.name.as_str())
        .collect();
    for expected in [
        "tess_math_add",
        "tess_math_greet",
        "tess_math_always_ok",
        "tess_math_always_err",
        "tess_math_boom",
        "tess_abi_version",
        "tess_abi_info",
        "tess_abi_last_error",
        "tess_abi_string_view",
        "tess_abi_string_release",
    ] {
        assert!(
            names.contains(&expected),
            "missing export {expected}: {names:?}"
        );
    }
    for hidden in ["tess_fn_add", "tess_str_new", "tess_alloc"] {
        assert!(
            !names.contains(&hidden),
            "internal symbol {hidden} must stay hidden: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dll_passes_static_abi_verification() {
    let dir = temp_dir("verify");
    let (dll, artifacts) = build_cdylib("math", &dir, &CodegenOptions::default());
    let manifest_path = dir.join(&artifacts.manifest_file_name);
    fs::write(&manifest_path, &artifacts.manifest_json).expect("write manifest");
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("abi")
        .arg("verify")
        .arg(&manifest_path)
        .arg("--library")
        .arg(&dll)
        .output()
        .expect("run tessrc abi verify");
    assert!(
        output.status.success(),
        "abi verify failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn exports_run_through_kernel32_loading() {
    let dir = temp_dir("run");
    let (dll, _artifacts) = build_cdylib("math", &dir, &CodegenOptions::default());
    let module = load(&dll);
    unsafe {
        let add: extern "C" fn(i64, i64, *mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_math_add"));
        let greet: extern "C" fn(View, *mut *mut c_void) -> i32 =
            std::mem::transmute(symbol(module, "tess_math_greet"));
        let always_ok: extern "C" fn(i64, *mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_math_always_ok"));
        let always_err: extern "C" fn(*mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_math_always_err"));
        let boom: extern "C" fn(*mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_math_boom"));
        let version: extern "C" fn() -> i32 =
            std::mem::transmute(symbol(module, "tess_abi_version"));
        let info: extern "C" fn() -> View = std::mem::transmute(symbol(module, "tess_abi_info"));
        let last_error: extern "C" fn() -> View =
            std::mem::transmute(symbol(module, "tess_abi_last_error"));
        let string_view: extern "C" fn(*mut c_void) -> View =
            std::mem::transmute(symbol(module, "tess_abi_string_view"));
        let release: extern "C" fn(*mut c_void) =
            std::mem::transmute(symbol(module, "tess_abi_string_release"));

        let mut out = 0i64;
        assert_eq!(add(2, 3, &mut out), 0);
        assert_eq!(out, 5);

        let mut text: *mut c_void = std::ptr::null_mut();
        let status = greet(
            View {
                data: b"abc".as_ptr(),
                len: 3,
            },
            &mut text,
        );
        assert_eq!(status, 0, "greet failed");
        assert_eq!(string_view(text).text(), "Hello, 3!");
        release(text);

        assert_eq!(always_ok(42, &mut out), 0);
        assert_eq!(out, 42);

        assert_eq!(always_err(&mut out), 3, "Result error maps to status 3");
        assert!(
            !last_error().bytes().is_empty(),
            "last_error must be recorded"
        );

        assert_eq!(boom(&mut out), 1, "panic maps to status 1");
        let panic_error = last_error().text();
        assert!(panic_error.contains("R10"), "panic error: {panic_error}");

        assert_eq!(version(), 1);
        let manifest = info();
        assert!(manifest.len > 0, "tess_abi_info must return the manifest");
        assert!(manifest.text().contains("\"schema\""));
    }
    unsafe {
        FreeLibrary(module);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[repr(C)]
struct Point {
    x: i64,
    y: i64,
}

#[test]
fn struct_and_slice_exports_run_through_kernel32_loading() {
    let dir = temp_dir("point");
    let (dll, _artifacts) = build_cdylib("point", &dir, &CodegenOptions::default());
    let module = load(&dll);
    unsafe {
        let sum: extern "C" fn(*const Point, *mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_point_sum"));
        let sum_slice: extern "C" fn(View, *mut i64) -> i32 =
            std::mem::transmute(symbol(module, "tess_point_sum_slice"));
        let mut out = 0i64;
        let point = Point { x: 20, y: 22 };
        assert_eq!(sum(&point, &mut out), 0);
        assert_eq!(out, 42);
        let items: [i64; 4] = [1, 2, 3, 4];
        assert_eq!(
            sum_slice(
                View {
                    data: items.as_ptr().cast(),
                    len: items.len(),
                },
                &mut out,
            ),
            0
        );
        assert_eq!(out, 10);
    }
    unsafe {
        FreeLibrary(module);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cdylib_builds_are_reproducible() {
    let first = temp_dir("repro-a");
    let second = temp_dir("repro-b");
    let (a, _) = build_cdylib("math", &first, &CodegenOptions::default());
    let (b, _) = build_cdylib("math", &second, &CodegenOptions::default());
    let left = fs::read(&a).expect("read first");
    let right = fs::read(&b).expect("read second");
    assert_eq!(left, right, "DLL builds must be byte-identical");
    let _ = fs::remove_dir_all(&first);
    let _ = fs::remove_dir_all(&second);
}

#[test]
fn debug_and_link_args_fail_closed() {
    let root = fixture("math");
    let manifest_path = root.join("tess.toml");
    let manifest_source = fs::read_to_string(&manifest_path).expect("read manifest");
    let manifest_file = manifest_path.to_string_lossy().to_string();
    let (manifest, _) = abi::parse_manifest(&manifest_source, &manifest_file);
    let manifest = manifest.expect("manifest");
    let lib_section = manifest.lib.clone().expect("lib section");
    let source_path = abi::root_path(&root, &lib_section).expect("root");
    let source = fs::read_to_string(&source_path).expect("read source");
    let (outcome, table) = tessrc::check_source_typed(&source);
    let (exports, structs, _) = abi::validate_lib(
        &manifest,
        &outcome.program,
        &manifest_file,
        &manifest_source,
        &source_path.to_string_lossy(),
        &source,
    );
    let artifacts = abi::generate_artifacts(&manifest, exports, structs);
    let dir = temp_dir("fail");
    let lib = dir.join("math.dll");
    let debug = CodegenOptions {
        source_file: source_path.to_string_lossy().to_string(),
        cdylib: true,
        debug: true,
        ..CodegenOptions::default()
    };
    let err = codegen::build_shared_library_typed_with(
        &outcome.program,
        &table,
        &source_path,
        &lib,
        false,
        &debug,
        &artifacts,
    )
    .expect_err("debug cdylib must fail");
    assert!(
        format!("{err}").contains("E4020"),
        "unexpected error: {err}"
    );

    let link_arg = CodegenOptions {
        link_args: vec!["-lfoo".to_string()],
        ..debug
    };
    let err = codegen::build_shared_library_typed_with(
        &outcome.program,
        &table,
        &source_path,
        &lib,
        false,
        &link_arg,
        &artifacts,
    )
    .expect_err("--link-arg cdylib must fail");
    assert!(
        format!("{err}").contains("E4020"),
        "unexpected error: {err}"
    );
    let _ = fs::remove_dir_all(&dir);
}
