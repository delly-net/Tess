//! M22G integration tests: self-hosted Linux cdylib code generation.
//!
//! Builds the `math` / `point` cdylib fixtures through the MIR backend and
//! `tess-link --shared`, then loads the resulting `.so` from a small C probe.
//! The probe is compiled with the system C compiler; when `cc` is unavailable
//! the load/run checks are skipped (printed, not silently passed).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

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
    let (outcome, table) = tessc::check_source_typed(&source);
    assert!(
        !tessc::has_errors(&outcome),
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

fn compile_probe(dir: &Path, source: &str) -> Option<PathBuf> {
    let Some(cc) = codegen::find_cc() else {
        eprintln!("skipping: C compiler `cc` not available");
        return None;
    };
    let source_path = dir.join("probe.c");
    let exe = dir.join("probe");
    fs::write(&source_path, source).expect("write probe");
    let output = Command::new(cc)
        .arg("-o")
        .arg(&exe)
        .arg(&source_path)
        .arg("-ldl")
        .output()
        .expect("run cc");
    assert!(
        output.status.success(),
        "probe compile failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(exe)
}

const MATH_PROBE: &str = r#"
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct { const unsigned char *data; int64_t len; } TessStrView;
typedef int32_t TessStatus;

int main(int argc, char **argv) {
    if (argc < 2) { return 1; }
    void *h = dlopen(argv[1], RTLD_NOW);
    if (!h) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 2; }
    TessStatus (*add)(int64_t,int64_t,int64_t*) = dlsym(h, "tess_math_add");
    TessStatus (*greet)(TessStrView, void**) = dlsym(h, "tess_math_greet");
    TessStatus (*ok)(int64_t,int64_t*) = dlsym(h, "tess_math_always_ok");
    TessStatus (*err)(int64_t*) = dlsym(h, "tess_math_always_err");
    TessStatus (*boom)(int64_t*) = dlsym(h, "tess_math_boom");
    uint32_t (*ver)(void) = dlsym(h, "tess_abi_version");
    TessStrView (*info)(void) = dlsym(h, "tess_abi_info");
    TessStrView (*last_error)(void) = dlsym(h, "tess_abi_last_error");
    TessStrView (*view)(void*) = dlsym(h, "tess_abi_string_view");
    void (*release)(void*) = dlsym(h, "tess_abi_string_release");
    if (!add || !greet || !ok || !err || !boom || !ver || !info || !last_error || !view || !release) {
        fprintf(stderr, "missing export\n");
        return 3;
    }
    /* Internal Tess functions and runtime members must stay hidden. */
    if (dlsym(h, "tess_fn_add") != 0 || dlsym(h, "tess_str_new") != 0) {
        fprintf(stderr, "internal symbol exported\n");
        return 4;
    }
    int64_t result = 0;
    if (add(2, 3, &result) != 0 || result != 5) { return 10; }
    TessStrView name = { (const unsigned char *)"abc", 3 };
    void *text = 0;
    if (greet(name, &text) != 0) { return 11; }
    TessStrView view_text = view(text);
    int greet_ok = view_text.len == 9 && memcmp(view_text.data, "Hello, 3!", 9) == 0;
    release(text);
    if (!greet_ok) { return 12; }
    if (ok(42, &result) != 0 || result != 42) { return 13; }
    if (err(&result) != 3) { return 14; }
    if (last_error().len == 0) { return 15; }
    if (boom(&result) != 1) { return 16; }
    if (ver() != 1) { return 17; }
    TessStrView abi = info();
    if (abi.len == 0 || memchr(abi.data, 't', abi.len) == 0) { return 18; }
    return 0;
}
"#;

const POINT_PROBE: &str = r#"
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>

typedef struct { long long x, y; } Point;
typedef struct { const void *data; int64_t len; } TessSliceView;

int main(int argc, char **argv) {
    if (argc < 2) { return 1; }
    void *h = dlopen(argv[1], RTLD_NOW);
    if (!h) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 2; }
    int32_t (*sum)(const Point*, int64_t*) = dlsym(h, "tess_point_sum");
    int32_t (*sum_slice)(TessSliceView, int64_t*) = dlsym(h, "tess_point_sum_slice");
    if (!sum || !sum_slice) { return 3; }
    Point p = { 20, 22 };
    int64_t result = 0;
    if (sum(&p, &result) != 0 || result != 42) { return 4; }
    int64_t items[4] = { 1, 2, 3, 4 };
    TessSliceView xs = { items, 4 };
    if (sum_slice(xs, &result) != 0 || result != 10) { return 5; }
    return 0;
}
"#;

#[test]
fn exports_run_through_a_c_consumer_and_hide_internals() {
    let dir = temp_dir("math");
    let lib = build_cdylib("math", &dir);
    let Some(probe) = compile_probe(&dir, MATH_PROBE) else {
        let _ = fs::remove_dir_all(&dir);
        return;
    };
    let run = Command::new(&probe).arg(&lib).output().expect("run probe");
    assert_eq!(
        run.status.code(),
        Some(0),
        "probe failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn struct_and_slice_exports_run_through_a_c_consumer() {
    let dir = temp_dir("point");
    let lib = build_cdylib("point", &dir);
    let Some(probe) = compile_probe(&dir, POINT_PROBE) else {
        let _ = fs::remove_dir_all(&dir);
        return;
    };
    let run = Command::new(&probe).arg(&lib).output().expect("run probe");
    assert_eq!(
        run.status.code(),
        Some(0),
        "probe failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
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
    let tessc = env!("CARGO_BIN_EXE_tessc");
    let output = Command::new(tessc)
        .arg("build")
        .arg("--lib")
        .arg("--manifest")
        .arg(work.join("tess.toml"))
        .arg("-o")
        .arg(work.join("dist"))
        .env_clear()
        .env("PATH", "/nonexistent")
        .output()
        .expect("run tessc");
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
