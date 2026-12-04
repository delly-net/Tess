//! Integration tests for v0.5 M21A/M21B: unsafe memory intrinsics, the
//! self-hosted runtime archive, the mmap-backed allocator, core string
//! primitives and scalar formatting.
//!
//! The archive/allocator tests require a Linux x86-64 host (the M21A/M21B
//! `build-runtime` slice); the `cc` link tests are skipped when no C compiler
//! is available, matching the existing toolchain-probe tests.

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

fn tessc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessc"))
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

    let output = tessc()
        .arg("check")
        .arg(&source)
        .output()
        .expect("run tessc check");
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
    let result = tessc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .output()
        .expect("run tessc build --emit-mir");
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
    let result = tessc()
        .arg("build-runtime")
        .arg("--target")
        .arg("x86_64-unknown-linux-gnu")
        .arg("-o")
        .arg(output)
        .env("TESS_RUNTIME_DIR", repo_root().join("runtime"))
        .output()
        .expect("run tessc build-runtime");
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
    assert!(text.contains("shim.o/"), "archive is missing shim.o");
    assert!(text.contains("start.o/"), "archive is missing start.o");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn allocator_links_and_runs() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping allocator link test: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("allocator");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("harness.c");
    fs::write(
        &harness,
        r#"extern long tess_alloc(long);
extern void tess_free(long);

int main(void) {
    long a = tess_alloc(32);
    long b = tess_alloc(64);
    if (a == 0 || b == 0) return 1;
    *(long *)a = 123;
    *(long *)b = 456;
    if (*(long *)a != 123 || *(long *)b != 456) return 2;
    tess_free(a);
    tess_free(b);
    long c = tess_alloc(16);
    if (c == 0) return 3;
    if (c != a) return 4;
    tess_free(c);
    /* Large requests use a dedicated mmap and are returned to the OS. */
    long big = tess_alloc(200000);
    if (big == 0) return 5;
    ((char *)big)[0] = 7;
    ((char *)big)[199999] = 9;
    if (((char *)big)[0] != 7 || ((char *)big)[199999] != 9) return 6;
    tess_free(big);
    return 0;
}
"#,
    )
    .expect("write harness");

    let executable = dir.join("harness");
    let link = Command::new(&cc)
        .arg("-o")
        .arg(&executable)
        .arg(&harness)
        .arg(&archive)
        .output()
        .expect("link harness");
    assert!(
        link.status.success(),
        "linking libtessrt.a failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    let run = Command::new(&executable).output().expect("run harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "allocator harness failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_strings_and_format_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime string probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("strings");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("strings.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <string.h>

typedef struct { int64_t rc; int64_t len; char *data; } TessStr;
extern void *tess_alloc(long);
extern void tess_free(void *);
extern TessStr *tess_str_new(const char *, long);
extern TessStr *tess_str_retain(TessStr *);
extern void tess_str_release(TessStr *);
extern long tess_str_len(TessStr *);
extern TessStr *tess_str_concat(TessStr *, TessStr *);
extern long tess_str_eq(TessStr *, TessStr *);
extern long tess_str_cmp(TessStr *, TessStr *);
extern long tess_str_contains(TessStr *, TessStr *);
extern long tess_str_starts_with(TessStr *, TessStr *);
extern long tess_str_ends_with(TessStr *, TessStr *);
extern TessStr *tess_str_trim(TessStr *);
extern TessStr *tess_str_to_upper(TessStr *);
extern TessStr *tess_str_to_lower(TessStr *);
extern TessStr *tess_i64_to_str(long);
extern TessStr *tess_bool_to_str(long);
extern TessStr *tess_char_to_str(long);

static int eq(TessStr *s, const char *lit) {
    long n = (long)strlen(lit);
    return s != 0 && s->len == n && memcmp(s->data, lit, (size_t)n) == 0;
}

int main(void) {
    /* Force several 64 KiB heap chunks, then free everything. */
    void *blocks[512];
    for (int i = 0; i < 512; i++) {
        blocks[i] = tess_alloc(256);
        if (!blocks[i]) return 1;
        memset(blocks[i], i & 0xFF, 256);
    }
    for (int i = 0; i < 512; i++) {
        if (((unsigned char *)blocks[i])[255] != (unsigned char)(i & 0xFF)) return 2;
        tess_free(blocks[i]);
    }

    TessStr *hello = tess_str_new("hello", 5);
    TessStr *world = tess_str_new("world", 5);
    if (!hello || !world) return 10;
    if (tess_str_len(hello) != 5) return 11;
    TessStr *both = tess_str_concat(hello, world);
    if (!eq(both, "helloworld")) return 12;
    if (tess_str_eq(hello, world) != 0) return 13;
    if (tess_str_eq(both, both) != 1) return 14;
    if (tess_str_cmp(hello, world) >= 0) return 15;
    if (tess_str_contains(both, world) != 1) return 16;
    if (tess_str_starts_with(both, hello) != 1) return 17;
    if (tess_str_ends_with(both, world) != 1) return 18;
    TessStr *padded = tess_str_new("  Hi\t\n", 6);
    TessStr *trimmed = tess_str_trim(padded);
    if (!eq(trimmed, "Hi")) return 19;
    TessStr *upper = tess_str_to_upper(hello);
    TessStr *lower = tess_str_to_lower(world);
    if (!eq(upper, "HELLO")) return 20;
    if (!eq(lower, "world")) return 21;
    tess_str_release(tess_str_retain(hello));
    tess_str_release(hello);
    tess_str_release(world);
    tess_str_release(both);
    tess_str_release(padded);
    tess_str_release(trimmed);
    tess_str_release(upper);
    tess_str_release(lower);

    if (!eq(tess_i64_to_str(0), "0")) return 30;
    if (!eq(tess_i64_to_str(42), "42")) return 31;
    if (!eq(tess_i64_to_str(-42), "-42")) return 32;
    if (!eq(tess_i64_to_str(INT64_MIN), "-9223372036854775808")) return 33;
    if (!eq(tess_bool_to_str(1), "true")) return 34;
    if (!eq(tess_bool_to_str(0), "false")) return 35;
    if (!eq(tess_char_to_str(65), "A")) return 36;
    TessStr *zhong = tess_char_to_str(20013);
    if (!eq(zhong, "\xE4\xB8\xAD")) return 37;
    if (!eq(tess_char_to_str(0xD800), "\xEF\xBF\xBD")) return 38;
    return 0;
}
"#,
    )
    .expect("write string harness");

    let executable = dir.join("strings");
    let link = Command::new(&cc)
        .arg("-o")
        .arg(&executable)
        .arg(&harness)
        .arg(&archive)
        .output()
        .expect("link string harness");
    assert!(
        link.status.success(),
        "linking libtessrt.a failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    let run = Command::new(&executable)
        .output()
        .expect("run string harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "runtime string harness failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}
