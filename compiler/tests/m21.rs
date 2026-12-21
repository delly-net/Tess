//! Integration tests for v0.5 M21A–M21H: unsafe memory intrinsics, the
//! self-hosted runtime archive, the mmap-backed allocator, core string and
//! array primitives, scalar/floating-point formatting, panic/io/path/fs/cli,
//! process pipes, the FFI boundary (views, error records, Result builders) and
//! the FFI guard (armed panics longjmp back to the C wrapper).
//!
//! The archive tests require a Linux x86-64 host (the M21 `build-runtime`
//! slice). v0.5 M24 removed the C-harness link tests: the same runtime
//! surfaces are exercised end-to-end by the self-hosted m22d/m22o/m22p/m22r/
//! m22u suites, and tests no longer depend on a C compiler.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m21-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[test]
fn unsafe_builtin_outside_unsafe_is_rejected() {
    let dir = temp_dir("unsafe-bad");
    let source = dir.join("bad.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    let p: Int = ptr_from_int(4096);\n    return;\n}\n",
    )
    .expect("write fixture");

    let output = tessrc()
        .arg("check")
        .arg(&source)
        .output()
        .expect("run tessrc check");
    let combined = normalize(&format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert_eq!(output.status.code(), Some(1), "output: {combined}");
    assert!(
        combined.contains("E4008") && combined.contains("unsafe builtin"),
        "expected E4008 unsafe-context diagnostic, got: {combined}"
    );
}

#[test]
fn unsafe_builtin_emits_memory_mir() {
    let dir = temp_dir("mir");
    let source = dir.join("ok.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    unsafe {\n        let p: Int = ptr_from_int(4096);\n        let b: Int = load_u8(p);\n        store_u8(p, 65);\n        store_i64(p, b);\n        let c: Int = load_i64(p);\n        ptr_add(p, 8);\n        memcpy(p, p, 0);\n        memmove(p, p, 0);\n        memset(p, 0, 0);\n    };\n    return;\n}\n",
    )
    .expect("write fixture");

    let output = dir.join("ok");
    let result = tessrc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .output()
        .expect("run tessrc build --emit-mir");
    let stderr = normalize(&String::from_utf8_lossy(&result.stderr));
    assert!(result.status.success(), "build failed: {stderr}");

    let mir =
        normalize(&fs::read_to_string(output.with_extension("mir")).expect("read emitted MIR"));
    assert!(mir.contains("load u8"), "MIR:\n{mir}");
    assert!(mir.contains("store u8"), "MIR:\n{mir}");
    assert!(mir.contains("memcpy"), "MIR:\n{mir}");
    assert!(mir.contains("memmove"), "MIR:\n{mir}");
    assert!(mir.contains("memset"), "MIR:\n{mir}");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn build_runtime(output: &Path) {
    let result = tessrc()
        .arg("build-runtime")
        .arg("--target")
        .arg("x86_64-unknown-linux-gnu")
        .arg("-o")
        .arg(output)
        .env("TESS_RUNTIME_DIR", repo_root().join("runtime"))
        .output()
        .expect("run tessrc build-runtime");
    let stderr = normalize(&String::from_utf8_lossy(&result.stderr));
    assert!(result.status.success(), "build-runtime failed: {stderr}");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn build_runtime_archive_is_deterministic() {
    let dir = temp_dir("runtime");
    let first = dir.join("first.a");
    let second = dir.join("second.a");
    build_runtime(&first);
    build_runtime(&second);

    let first_bytes = fs::read(&first).expect("read first archive");
    let second_bytes = fs::read(&second).expect("read second archive");
    assert_eq!(first_bytes, second_bytes, "archive is not deterministic");
    assert!(first_bytes.starts_with(b"!<arch>\n"));
    let text = String::from_utf8_lossy(&first_bytes);
    assert!(text.contains("mem.o/"), "archive is missing mem.o");
    assert!(text.contains("string.o/"), "archive is missing string.o");
    assert!(text.contains("format.o/"), "archive is missing format.o");
    assert!(text.contains("array.o/"), "archive is missing array.o");
    assert!(text.contains("panic.o/"), "archive is missing panic.o");
    assert!(text.contains("io.o/"), "archive is missing io.o");
    assert!(text.contains("path.o/"), "archive is missing path.o");
    assert!(text.contains("fs.o/"), "archive is missing fs.o");
    assert!(text.contains("cli.o/"), "archive is missing cli.o");
    assert!(text.contains("process.o/"), "archive is missing process.o");
    assert!(text.contains("ffi.o/"), "archive is missing ffi.o");
    assert!(
        text.contains("ffi_guard.o/"),
        "archive is missing ffi_guard.o"
    );
    assert!(text.contains("plugin.o/"), "archive is missing plugin.o");
    assert!(
        text.contains("plugin_os.o/"),
        "archive is missing plugin_os.o"
    );
    assert!(text.contains("shim.o/"), "archive is missing shim.o");
    assert!(text.contains("start.o/"), "archive is missing start.o");
}

// v0.5 M24: the `cc`-linked runtime harness tests (allocator, string/format,
// array/float, panic/io/path, fs/cli, process, ffi, ffi-guard and plugin) were
// removed with the C toolchain path. Equivalent coverage lives in the
// self-hosted end-to-end suites listed in the module documentation above.
