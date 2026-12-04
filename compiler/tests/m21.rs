//! Integration tests for v0.5 M21A–M21H: unsafe memory intrinsics, the
//! self-hosted runtime archive, the mmap-backed allocator, core string and
//! array primitives, scalar/floating-point formatting, panic/io/path/fs/cli,
//! process pipes, the FFI boundary (views, error records, Result builders) and
//! the FFI guard (armed panics longjmp back to the C wrapper).
//!
//! The archive/allocator tests require a Linux x86-64 host (the M21
//! `build-runtime` slice); the `cc` link tests are skipped when no C compiler
//! is available, matching the existing toolchain-probe tests.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_arrays_and_floats_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime array probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("arrays");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("arrays.c");
    fs::write(
        &harness,
        r#"#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct { int64_t rc; int64_t len; char *data; } TessStr;
typedef struct { int64_t len; void *data; } TessArray;

extern void *tess_mir_alloc(long);
extern TessArray *tess_mir_array_new(long, long, int32_t);
extern void tess_mir_array_push(TessArray *, long);
extern TessArray *tess_array_clone(TessArray *, long);
extern void tess_array_ensure_unique(TessArray *, long, int32_t);
extern void tess_array_release(TessArray *);
extern void tess_array_release_temp(TessArray *);
extern TessArray *tess_array_slice(TessArray *, long, long, long, int32_t);
extern long tess_array_contains_int(TessArray *, long, long);
extern long tess_array_contains_str(TessArray *, TessStr *);
extern long tess_array_contains_ptr(TessArray *, void *);
extern void tess_array_sort(TessArray *, long, int32_t);
extern TessStr *tess_str_new(const char *, long);
extern void tess_str_release(TessStr *);
extern TessStr *tess_f64_to_str(double);
extern TessStr *tess_f32_to_str(float);

static int eq(TessStr *s, const char *lit) {
    long n = (long)strlen(lit);
    return s != 0 && s->len == n && memcmp(s->data, lit, (size_t)n) == 0;
}

static int check_f64(double value) {
    char buffer[64];
    snprintf(buffer, sizeof(buffer), "%.15g", value);
    TessStr *s = tess_f64_to_str(value);
    int ok = eq(s, buffer);
    if (!ok) {
        fprintf(stderr, "f64 %.17g -> `%.*s`, expected `%s`\n", value,
                s ? (int)s->len : 0, s ? s->data : "", buffer);
    }
    tess_str_release(s);
    return ok;
}

static int check_f32(float value) {
    char buffer[64];
    snprintf(buffer, sizeof(buffer), "%.7g", (double)value);
    TessStr *s = tess_f32_to_str(value);
    int ok = eq(s, buffer);
    if (!ok) {
        fprintf(stderr, "f32 %.9g -> `%.*s`, expected `%s`\n", (double)value,
                s ? (int)s->len : 0, s ? s->data : "", buffer);
    }
    tess_str_release(s);
    return ok;
}

int main(void) {
    double values[] = {0.0, -0.0, 1.0, -1.0, 0.5, 0.1, 1.5, 3.141592653589793,
                       123.456, 123456789012345.0, 1e15, 1e16, 1e20, 1e-5,
                       1e-4, 0.00012345, 1e-7, 1e300, -2.5e-10, 2.5e-10,
                       -123.456, 100000.0, 999999.0, 1234.5678, 0.0001,
                       1e-300, 42.0, 1.7976931348623157e308, 6.25, 0.0078125};
    for (unsigned i = 0; i < sizeof(values) / sizeof(values[0]); i++) {
        if (!check_f64(values[i])) return 1;
    }
    if (!eq(tess_f64_to_str(NAN), "nan")) return 2;
    if (!eq(tess_f64_to_str(INFINITY), "inf")) return 3;
    if (!eq(tess_f64_to_str(-INFINITY), "-inf")) return 4;

    float floats[] = {0.1f, 1.5f, 3.1415927f, 1e-7f, 1e20f, -123.456f, 0.5f,
                      2.0f, 0.0f, -0.0f, 1e-30f, 1.234567f};
    for (unsigned i = 0; i < sizeof(floats) / sizeof(floats[0]); i++) {
        if (!check_f32(floats[i])) return 5;
    }
    if (!eq(tess_f32_to_str(NAN), "nan")) return 6;

    long *zeros = (long *)tess_mir_alloc(32);
    if (!zeros || zeros[0] != 0 || zeros[3] != 0) return 10;

    TessArray *array = tess_mir_array_new(0, 8, 0);
    if (!array || array->len != 0) return 11;
    tess_mir_array_push(array, 3);
    tess_mir_array_push(array, 1);
    tess_mir_array_push(array, 2);
    tess_mir_array_push(array, 9);
    int64_t *items = (int64_t *)array->data;
    if (array->len != 4 || items[0] != 3 || items[3] != 9) return 12;
    if (!tess_array_contains_int(array, 9, 8)) return 13;
    if (tess_array_contains_int(array, 7, 8)) return 14;
    tess_array_sort(array, 8, 0);
    items = (int64_t *)array->data;
    if (items[0] != 1 || items[1] != 2 || items[2] != 3 || items[3] != 9) return 15;

    TessArray *copy = tess_array_clone(array, 8);
    if (!copy || copy->data != array->data || copy->len != 4) return 16;
    tess_array_ensure_unique(copy, 8, 0);
    if (copy->data == array->data) return 17;
    int64_t *copied = (int64_t *)copy->data;
    if (copied[0] != 1 || copied[3] != 9) return 18;
    copied[0] = 40;
    items = (int64_t *)array->data;
    if (items[0] != 1) return 19;

    TessArray *slice = tess_array_slice(array, 1, 3, 8, 0);
    if (!slice || slice->len != 2) return 20;
    int64_t *sliced = (int64_t *)slice->data;
    if (sliced[0] != 2 || sliced[1] != 3) return 21;

    TessStr *alpha = tess_str_new("alpha", 5);
    TessStr *beta = tess_str_new("beta", 4);
    TessStr *missing = tess_str_new("nope", 4);
    TessArray *strings = tess_mir_array_new(2, 8, 1);
    if (!strings) return 22;
    ((TessStr **)strings->data)[0] = alpha;
    ((TessStr **)strings->data)[1] = beta;
    if (!tess_array_contains_str(strings, alpha)) return 23;
    if (tess_array_contains_str(strings, missing)) return 24;
    if (!tess_array_contains_ptr(strings, beta)) return 25;
    tess_array_sort(strings, 8, 2);
    if (((TessStr **)strings->data)[0] != alpha) return 26;
    TessArray *string_slice = tess_array_slice(strings, 0, 1, 8, 1);
    if (!string_slice || string_slice->len != 1) return 27;

    tess_array_release_temp(string_slice);
    tess_array_release(slice);
    tess_array_release(strings);
    if (strings->data != NULL) return 28;
    tess_array_release(copy);
    tess_array_release(array);
    tess_str_release(alpha);
    tess_str_release(beta);
    tess_str_release(missing);
    return 0;
}
"#,
    )
    .expect("write array harness");

    let executable = dir.join("arrays");
    let link = Command::new(&cc)
        .arg("-o")
        .arg(&executable)
        .arg(&harness)
        .arg(&archive)
        .arg("-lm")
        .output()
        .expect("link array harness");
    assert!(
        link.status.success(),
        "linking libtessrt.a failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    let run = Command::new(&executable)
        .output()
        .expect("run array harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "runtime array harness failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_panic_io_and_path_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime panic/io/path probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("panic-io-path");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("panic_io_path.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef struct { int64_t rc; int64_t len; char *data; } TessStr;

extern TessStr *tess_str_new(const char *, long);
extern void tess_str_release(TessStr *);
extern void tess_free(void *);
extern long tess_io_std_handle(int32_t);
extern int32_t tess_io_write(int64_t, TessStr *);
extern int32_t tess_io_flush(int64_t);
extern char *tess_io_read_line(int64_t *);
extern TessStr *tess_path_join(TessStr *, TessStr *);
extern TessStr *tess_path_basename(TessStr *);
extern TessStr *tess_path_dirname(TessStr *);
extern TessStr *tess_path_extension(TessStr *);
extern void tess_set_loc(const char *, int32_t, int32_t);
extern void tess_set_json_errors(int32_t);
extern void tess_frame_push(const char *, int32_t);
extern void tess_frame_pop(void);
extern void tess_panic_overflow(void);
extern void tess_panic_bounds(int64_t, int64_t);

static int eq(TessStr *s, const char *lit) {
    long n = (long)strlen(lit);
    return s != 0 && s->len == n && memcmp(s->data, lit, (size_t)n) == 0;
}

static int wait_status(pid_t pid) {
    int status = 0;
    if (waitpid(pid, &status, 0) != pid) return -1;
    if (!WIFEXITED(status)) return -2;
    return WEXITSTATUS(status);
}

int main(void) {
    TessStr *hello = tess_str_new("hello\n", 6);
    if (!hello) return 1;
    if (tess_io_std_handle(2) != 2) return 2;
    if (tess_io_write(1, hello) != 0) return 3;
    if (tess_io_flush(1) != 0) return 4;
    if (tess_io_write(3, hello) != -1) return 5;
    if (tess_io_flush(3) != -1) return 6;
    tess_str_release(hello);

    int64_t n = -1;
    char *line = tess_io_read_line(&n);
    if (!line || n != 3 || memcmp(line, "abc", 3) != 0) return 7;
    char *eof = tess_io_read_line(&n);
    if (eof != 0 || n != 0) return 8;
    tess_free(line);

    TessStr *a = tess_str_new("a", 1);
    TessStr *b = tess_str_new("b", 1);
    TessStr *a_slash = tess_str_new("a/", 2);
    TessStr *empty = tess_str_new("", 0);
    TessStr *path = tess_str_new("/a/b.txt", 8);
    TessStr *plain = tess_str_new("abc", 3);
    TessStr *trailing = tess_str_new("/a/", 3);
    if (!a || !b || !a_slash || !empty || !path || !plain || !trailing) return 9;

    TessStr *j1 = tess_path_join(a, b);
    TessStr *j2 = tess_path_join(a_slash, b);
    TessStr *j3 = tess_path_join(empty, b);
    if (!eq(j1, "a/b")) return 10;
    if (!eq(j2, "a/b")) return 11;
    if (!eq(j3, "b")) return 12;
    if (!eq(tess_path_basename(path), "b.txt")) return 13;
    if (!eq(tess_path_basename(plain), "abc")) return 14;
    if (!eq(tess_path_dirname(path), "/a")) return 15;
    if (!eq(tess_path_dirname(plain), ".")) return 16;
    if (!eq(tess_path_dirname(trailing), "/")) return 17;
    if (!eq(tess_path_extension(path), "txt")) return 18;
    if (tess_path_extension(plain) != 0) return 19;

    pid_t pid = fork();
    if (pid == 0) {
        tess_set_loc("demo.tess", 7, 3);
        tess_frame_push("main", 7);
        tess_frame_push("helper", 4);
        tess_panic_overflow();
        _exit(99);
    }
    if (pid < 0) return 20;
    if (wait_status(pid) != 1) return 21;

    pid = fork();
    if (pid == 0) {
        tess_set_json_errors(1);
        tess_set_loc("demo.tess", 9, 5);
        tess_frame_push("main", 9);
        tess_panic_bounds(5, 3);
        _exit(99);
    }
    if (pid < 0) return 22;
    if (wait_status(pid) != 1) return 23;

    tess_str_release(a);
    tess_str_release(b);
    tess_str_release(a_slash);
    tess_str_release(empty);
    tess_str_release(path);
    tess_str_release(plain);
    tess_str_release(trailing);
    return 0;
}
"#,
    )
    .expect("write panic/io/path harness");

    let executable = dir.join("panic_io_path");
    let link = Command::new(&cc)
        .arg("-o")
        .arg(&executable)
        .arg(&harness)
        .arg(&archive)
        .output()
        .expect("link panic/io/path harness");
    assert!(
        link.status.success(),
        "linking libtessrt.a failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    let mut child = Command::new(&executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn panic/io/path harness");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(b"abc\r\n")
        .expect("write stdin");
    let run = child.wait_with_output().expect("run panic/io/path harness");
    let stderr = normalize(&String::from_utf8_lossy(&run.stderr));
    assert_eq!(
        run.status.code(),
        Some(0),
        "runtime panic/io/path harness failed: {stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "hello\n",
        "unexpected stdout, stderr: {stderr}"
    );
    assert!(
        stderr.contains("panic[R1001]: integer overflow"),
        "missing human panic message: {stderr}"
    );
    assert!(
        stderr.contains("  --> demo.tess:7:3"),
        "missing panic location: {stderr}"
    );
    assert!(stderr.contains("stack:"), "missing stack header: {stderr}");
    assert!(
        stderr.contains("  main at demo.tess:7"),
        "missing frame `main`: {stderr}"
    );
    assert!(
        stderr.contains("  helper at demo.tess:4"),
        "missing frame `helper`: {stderr}"
    );
    assert!(
        stderr.contains("\"code\":\"R1002\""),
        "missing JSON panic code: {stderr}"
    );
    assert!(
        stderr.contains("\"message\":\"index out of bounds: index 5, length 3\""),
        "missing JSON panic message: {stderr}"
    );
    assert!(
        stderr.contains("\"stack\":[{\"function\":\"main\",\"line\":9}]"),
        "missing JSON stack: {stderr}"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_fs_and_cli_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime fs/cli probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("fs-cli");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let work = dir.join("work");
    fs::create_dir_all(&work).expect("create work dir");
    fs::write(work.join(".hidden"), b"ignored").expect("write hidden file");

    let harness = dir.join("fs_cli.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef struct { int64_t len; void *data; } TessArray;
typedef struct { int64_t rc; int64_t len; char *data; } TessStr;

extern char *tess_fs_read_text(const char *, int64_t, int64_t *);
extern int32_t tess_fs_write_text(const char *, int64_t, const char *, int64_t);
extern int32_t tess_fs_copy(const char *, int64_t, const char *, int64_t);
extern int32_t tess_fs_exists(const char *, int64_t);
extern int32_t tess_fs_is_dir(const char *, int64_t);
extern int32_t tess_fs_remove(const char *, int64_t);
extern TessArray *tess_fs_list_dir(const char *, int64_t);
extern const char *tess_last_error(void);
extern void tess_free(void *);
extern void tess_array_release(TessArray *);
extern TessStr *tess_str_new(const char *, int64_t);
extern void tess_str_release(TessStr *);
extern TessArray *tess_cli_args(void);
extern TessStr *tess_cli_env(TessStr *);
extern void tess_set_args(int, char **);
extern int64_t tess_test_index(int, char **);
extern void tess_exit(int32_t);

static int64_t slen(const char *s) { return (int64_t)strlen(s); }

static int wait_status(pid_t pid) {
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) return -1;
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    return -1;
}

int main(int argc, char **argv) {
    if (argc < 2) return 90;
    char file[4096], copy[4096], hidden[4096], dir[4096], missing[4096];
    snprintf(dir, sizeof dir, "%s", argv[1]);
    snprintf(file, sizeof file, "%s/a.txt", dir);
    snprintf(copy, sizeof copy, "%s/b.txt", dir);
    snprintf(hidden, sizeof hidden, "%s/.hidden", dir);
    snprintf(missing, sizeof missing, "%s/nope.txt", dir);

    const char *text = "hello\r\nworld";
    if (tess_fs_write_text(file, slen(file), text, slen(text)) != 0) return 1;
    int64_t len = -1;
    char *read = tess_fs_read_text(file, slen(file), &len);
    if (read == NULL || len != (int64_t)strlen(text)) return 2;
    if (memcmp(read, text, (size_t)len) != 0) return 3;
    if (read[len] != '\0') return 4;
    tess_free(read);

    if (tess_fs_exists(file, slen(file)) != 1) return 5;
    if (tess_fs_exists(missing, slen(missing)) != 0) return 6;
    if (tess_fs_is_dir(dir, slen(dir)) != 1) return 7;
    if (tess_fs_is_dir(file, slen(file)) != 0) return 8;

    if (tess_fs_copy(file, slen(file), copy, slen(copy)) != 0) return 9;
    read = tess_fs_read_text(copy, slen(copy), &len);
    if (read == NULL || len != (int64_t)strlen(text)) return 10;
    tess_free(read);

    TessArray *entries = tess_fs_list_dir(dir, slen(dir));
    if (entries == NULL || entries->len != 2) return 11;
    TessStr **items = (TessStr **)entries->data;
    if (items[0]->len != 5 || memcmp(items[0]->data, "a.txt", 5) != 0) return 12;
    if (items[1]->len != 5 || memcmp(items[1]->data, "b.txt", 5) != 0) return 13;
    tess_array_release(entries);

    if (tess_fs_read_text(missing, slen(missing), &len) != NULL) return 14;
    if (strncmp(tess_last_error(), "open `", 6) != 0) return 15;
    if (strstr(tess_last_error(), "No such file or directory") == NULL) return 16;

    if (tess_fs_remove(hidden, slen(hidden)) != 0) return 17;
    if (tess_fs_remove(copy, slen(copy)) != 0) return 18;
    if (tess_fs_remove(file, slen(file)) != 0) return 19;
    if (tess_fs_remove(dir, slen(dir)) != 0) return 20;
    if (tess_fs_exists(file, slen(file)) != 0) return 21;

    tess_set_args(argc, argv);
    TessArray *args = tess_cli_args();
    if (args == NULL || args->len != argc) return 22;
    TessStr **arg_items = (TessStr **)args->data;
    if (arg_items[0]->len != (int64_t)strlen(argv[0])) return 23;
    if (arg_items[1]->len != slen(dir)) return 24;
    tess_array_release(args);

    TessStr *name = tess_str_new("PATH", 4);
    TessStr *value = tess_cli_env(name);
    if (value == NULL || value->len <= 0) return 25;
    tess_str_release(value);
    tess_str_release(name);
    TessStr *absent = tess_str_new("TESS_NOT_SET_12345", 18);
    if (tess_cli_env(absent) != NULL) return 26;
    tess_str_release(absent);

    if (tess_test_index(argc, argv) != 0) return 27;
    char *fake_argv[3];
    fake_argv[0] = argv[0];
    fake_argv[1] = (char *)"  42";
    fake_argv[2] = NULL;
    if (tess_test_index(2, fake_argv) != 42) return 28;

    pid_t pid = fork();
    if (pid == 0) {
        tess_exit(7);
        _exit(99);
    }
    if (pid < 0) return 29;
    if (wait_status(pid) != 7) return 30;
    return 0;
}
"#,
    )
    .expect("write fs/cli harness");

    let executable = dir.join("fs_cli");
    let link = Command::new(&cc)
        .arg("-o")
        .arg(&executable)
        .arg(&harness)
        .arg(&archive)
        .output()
        .expect("link fs/cli harness");
    assert!(
        link.status.success(),
        "linking libtessrt.a failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    let run = Command::new(&executable)
        .arg(&work)
        .output()
        .expect("run fs/cli harness");
    let stderr = normalize(&String::from_utf8_lossy(&run.stderr));
    assert_eq!(
        run.status.code(),
        Some(0),
        "runtime fs/cli harness failed: {stderr}"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_process_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime process probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("process");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("process.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct { int64_t len; void *data; } TessArray;
typedef struct { int64_t rc; int64_t len; char *data; } TessStr;
typedef struct { int64_t code; TessStr *out; TessStr *err; } ProcResult;

extern ProcResult *tess_process_run(const char *, int64_t, TessArray *);
extern int64_t tess_proc_spawn(const char *, int64_t, TessArray *);
extern TessStr *tess_proc_read_chunk(int64_t, int64_t, int64_t *);
extern int32_t tess_proc_write_str(int64_t, TessStr *);
extern void tess_proc_close_stdin(int64_t);
extern int64_t tess_proc_wait(int64_t);
extern int32_t tess_stdio_poll(int64_t, int32_t);
extern TessStr *tess_stdin_read_chunk(int64_t, int64_t *);
extern int32_t tess_stdout_write_str(TessStr *);
extern int64_t tess_array_buf_new(int64_t, int64_t, int32_t);
extern TessStr *tess_str_new(const char *, int64_t);

static int64_t slen(const char *s) { return (int64_t)strlen(s); }

static TessArray *make_args(int count, const char **items) {
    int64_t buf = tess_array_buf_new(count, 8, 1);
    if (buf == 0) return NULL;
    TessStr **slots = (TessStr **)(void *)buf;
    for (int i = 0; i < count; i++) {
        slots[i] = tess_str_new(items[i], slen(items[i]));
    }
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) return NULL;
    array->len = count;
    array->data = (void *)buf;
    return array;
}

static size_t read_all(int64_t handle, char *out, size_t cap) {
    size_t used = 0;
    for (;;) {
        int64_t got = -1;
        TessStr *chunk = tess_proc_read_chunk(handle, 4096, &got);
        if (chunk == NULL || got <= 0) break;
        if (used + (size_t)got < cap) {
            memcpy(out + used, chunk->data, (size_t)got);
            used += (size_t)got;
        }
    }
    if (cap > 0) out[used < cap ? used : cap - 1] = '\0';
    return used;
}

int main(void) {
    const char *script[] = {"-c", "echo out; echo err >&2; exit 3"};
    TessArray *args = make_args(2, script);
    if (args == NULL) return 1;
    ProcResult *run = tess_process_run("/bin/sh", 7, args);
    if (run == NULL) return 2;
    if (run->code != 3) return 3;
    if (run->out == NULL || run->out->len != 4 ||
        memcmp(run->out->data, "out\n", 4) != 0) return 4;
    if (run->err == NULL || run->err->len != 4 ||
        memcmp(run->err->data, "err\n", 4) != 0) return 5;

    const char *hello[] = {"hello"};
    TessArray *hello_args = make_args(1, hello);
    if (hello_args == NULL) return 10;
    int64_t echo = tess_proc_spawn("/bin/echo", 9, hello_args);
    if (echo == 0) return 11;
    int32_t mask = 0;
    for (int attempt = 0; attempt < 200; attempt++) {
        mask = tess_stdio_poll(echo, 20);
        if ((mask & 2) != 0 || (mask & 4) != 0) break;
        usleep(2000);
    }
    if ((mask & 2) == 0) return 12;
    char out[64];
    read_all(echo, out, sizeof out);
    if (strcmp(out, "hello\n") != 0) return 13;
    if (tess_proc_wait(echo) != 0) return 14;

    int64_t cat = tess_proc_spawn("/bin/cat", 8, NULL);
    if (cat == 0) return 20;
    TessStr *payload = tess_str_new("abc\n", 4);
    if (payload == NULL) return 21;
    if (tess_proc_write_str(cat, payload) != 0) return 22;
    tess_proc_close_stdin(cat);
    char back[64];
    read_all(cat, back, sizeof back);
    if (strcmp(back, "abc\n") != 0) return 23;
    if (tess_proc_wait(cat) != 0) return 24;

    int64_t empty_len = -1;
    TessStr *empty = tess_stdin_read_chunk(16, &empty_len);
    if (empty == NULL || empty_len != 0) return 30;

    TessStr *stdout_text = tess_str_new("stdout-probe\n", 13);
    if (stdout_text == NULL) return 40;
    if (tess_stdout_write_str(stdout_text) != 0) return 41;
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
        "process harness failed with status {:?}: stdout={} stderr={}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_ffi_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime ffi probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("ffi");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("ffi.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct { const unsigned char *data; int64_t len; } View;
typedef struct { int64_t len; void *data; } TessArray;
typedef struct { int64_t rc; int64_t len; char *data; } TessStr;
typedef struct { int64_t tag; void *payload; } Result;
typedef struct { int64_t code; void *message; } Error;

extern TessStr *tess_str_new(const char *, long);
extern View tess_abi_last_error(void);
extern View tess_abi_string_view(const TessStr *);
extern View tess_abi_array_view(const TessArray *);
extern void tess_abi_string_release(void *);
extern void tess_abi_array_release(void *);
extern TessArray *tess_array_from_view(const void *, long, long, int);
extern void tess_ffi_set_error(int, const char *, long);
extern void tess_ffi_set_error_from_handle(int, TessStr *);
extern void tess_ffi_set_invalid(const char *);
extern void *tess_abi_result_ok(long, int);
extern void *tess_abi_result_from_status(int, const unsigned char *, long);

static int check(View view, const char *expect) {
    size_t length = strlen(expect);
    if (view.len != (int64_t)length) {
        fprintf(stderr, "view length %ld, expected %zu\n", (long)view.len, length);
        return 0;
    }
    return memcmp(view.data, expect, length) == 0;
}

int main(void) {
    View empty = tess_abi_last_error();
    if (empty.len != 0 || empty.data == NULL) return 1;

    TessStr *text = tess_str_new("hi", 2);
    if (text == NULL) return 2;
    if (!check(tess_abi_string_view(text), "hi")) return 3;
    View null_string = tess_abi_string_view(NULL);
    if (null_string.data != NULL || null_string.len != 0) return 4;

    const char *raw = "a\"b\n\\";
    tess_ffi_set_error(7, raw, (long)strlen(raw));
    if (!check(tess_abi_last_error(), "{\"code\":7,\"message\":\"a\\\"b\\n\\\\\"}")) return 5;
    tess_ffi_set_error_from_handle(42, text);
    if (!check(tess_abi_last_error(), "{\"code\":42,\"message\":\"hi\"}")) return 6;
    tess_ffi_set_invalid("bad arg");
    if (!check(tess_abi_last_error(), "{\"code\":9002,\"message\":\"bad arg\"}")) return 7;
    tess_abi_string_release(text);

    int64_t source[3] = {11, 22, 33};
    TessArray *array = tess_array_from_view(source, 3, 8, 0);
    if (array == NULL) return 8;
    View array_view = tess_abi_array_view(array);
    if (array_view.len != 3 || memcmp(array_view.data, source, sizeof source) != 0) return 9;
    tess_abi_array_release(array);
    View null_array = tess_abi_array_view(NULL);
    if (null_array.data != NULL || null_array.len != 0) return 10;

    Result *ok = tess_abi_result_ok(99, 1);
    if (ok == NULL || ok->tag != 0 || ok->payload != (void *)99) return 11;
    Result *ok_empty = tess_abi_result_ok(7, 0);
    if (ok_empty == NULL || ok_empty->tag != 0 || ok_empty->payload != 0) return 12;

    const char *invalid_json = "{\"message\":\"x\\ny\"}";
    Result *invalid = tess_abi_result_from_status(2, (const unsigned char *)invalid_json, (long)strlen(invalid_json));
    if (invalid == NULL || invalid->tag != 1) return 13;
    Error *invalid_error = (Error *)invalid->payload;
    if (invalid_error == NULL || invalid_error->code != 9002) return 14;
    if (!check(tess_abi_string_view((TessStr *)invalid_error->message), "x\ny")) return 15;

    const char *error_json = "{\"code\":7,\"message\":\"boom\"}";
    Result *failure = tess_abi_result_from_status(3, (const unsigned char *)error_json, (long)strlen(error_json));
    Error *failure_error = (Error *)failure->payload;
    if (failure_error == NULL || failure_error->code != 7) return 16;
    if (!check(tess_abi_string_view((TessStr *)failure_error->message), "boom")) return 17;

    const char *panic_text = "R1003: bad";
    Result *panicked = tess_abi_result_from_status(1, (const unsigned char *)panic_text, (long)strlen(panic_text));
    Error *panic_error = (Error *)panicked->payload;
    if (panic_error == NULL || panic_error->code != 1104) return 18;
    if (!check(tess_abi_string_view((TessStr *)panic_error->message), "plugin panic: R1003: bad")) return 19;

    const char *nope_json = "{\"message\":\"nope\"}";
    Result *status4 = tess_abi_result_from_status(4, (const unsigned char *)nope_json, (long)strlen(nope_json));
    Error *status4_error = (Error *)status4->payload;
    if (status4_error == NULL || status4_error->code != 4) return 20;
    if (!check(tess_abi_string_view((TessStr *)status4_error->message), "nope")) return 21;

    Result *status5 = tess_abi_result_from_status(5, (const unsigned char *)"", 0);
    Error *status5_error = (Error *)status5->payload;
    if (status5_error == NULL || status5_error->code != 5) return 22;
    if (!check(tess_abi_string_view((TessStr *)status5_error->message), "plugin internal error (status 5)")) return 23;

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
        "ffi harness failed with status {:?}: stdout={} stderr={}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_ffi_guard_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime ffi guard probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("ffi-guard");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let harness = dir.join("ffi_guard.c");
    fs::write(
        &harness,
        r#"#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef struct { const unsigned char *data; int64_t len; } View;

extern jmp_buf *tess_ffi_jmp_buffer(void);
extern void tess_ffi_guard_arm(void);
extern void tess_ffi_guard_disarm(void);
extern View tess_abi_last_error(void);
extern void tess_panic_overflow(void);
extern void tess_panic_div_zero(void);
extern void tess_panic_bounds(int64_t index, int64_t length);

static int check(View view, const char *expect) {
    size_t length = strlen(expect);
    if (view.len != (int64_t)length) return 0;
    return memcmp(view.data, expect, length) == 0;
}

int main(void) {
    volatile int jumped = 0;
    volatile int code = 0;

    code = setjmp(*tess_ffi_jmp_buffer());
    if (code != 0) {
        jumped = code;
    } else {
        tess_ffi_guard_arm();
        tess_panic_overflow();
        return 90;
    }
    if (jumped == 0) return 1;
    if (!check(tess_abi_last_error(), "{\"code\":\"R1001\",\"message\":\"integer overflow\"}")) return 2;

    /* A second arm/longjmp cycle reuses the same buffer. */
    jumped = 0;
    code = setjmp(*tess_ffi_jmp_buffer());
    if (code != 0) {
        jumped = code;
    } else {
        tess_ffi_guard_arm();
        tess_panic_div_zero();
        return 91;
    }
    if (jumped == 0) return 3;
    if (!check(tess_abi_last_error(), "{\"code\":\"R1003\",\"message\":\"division by zero\"}")) return 4;

    /* The formatted bounds message crosses the guard unchanged. */
    jumped = 0;
    code = setjmp(*tess_ffi_jmp_buffer());
    if (code != 0) {
        jumped = code;
    } else {
        tess_ffi_guard_arm();
        tess_panic_bounds(7, 3);
        return 92;
    }
    if (jumped == 0) return 5;
    if (!check(tess_abi_last_error(), "{\"code\":\"R1002\",\"message\":\"index out of bounds: index 7, length 3\"}")) return 6;

    /* After longjmp the guard is disarmed: an unarmed panic exits 1. */
    pid_t child = fork();
    if (child == 0) {
        tess_panic_overflow();
        _exit(93);
    }
    if (child < 0) return 7;
    int status = 0;
    if (waitpid(child, &status, 0) != child) return 8;
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 1) return 9;

    return 0;
}
"#,
    )
    .expect("write guard harness");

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
        "ffi guard harness failed with status {:?}: stdout={} stderr={}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn runtime_plugin_link_and_run() {
    let Some(cc) = tessc::codegen::find_cc() else {
        eprintln!("skipping runtime plugin probe: no C compiler (`cc`) found");
        return;
    };
    let dir = temp_dir("plugin");
    let archive = dir.join("libtessrt.a");
    build_runtime(&archive);

    let plugin_source = dir.join("plugin.c");
    fs::write(
        &plugin_source,
        r#"#include <stdint.h>
#include <string.h>

typedef struct { const unsigned char *data; int64_t len; } View;

uint32_t tess_abi_version(void) { return 1; }

View tess_abi_info(void) {
    static const char *json = "{\"schema\":\"tess-abi/1\",\"layout\":\"tess-rt/1\",\"hash\":\"abc\"}";
    View view;
    view.data = (const unsigned char *)json;
    view.len = (int64_t)strlen(json);
    return view;
}

View tess_abi_last_error(void) {
    View view;
    view.data = 0;
    view.len = 0;
    return view;
}

int64_t plugin_add(int64_t a, int64_t b) { return a + b; }
"#,
    )
    .expect("write plugin source");

    let plugin = dir.join("libplug.so");
    let build = Command::new(&cc)
        .arg("-shared")
        .arg("-fPIC")
        .arg("-o")
        .arg(&plugin)
        .arg(&plugin_source)
        .output()
        .expect("build plugin");
    assert!(
        build.status.success(),
        "building plugin failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let bad_sha = dir.join("libplug-bad-sha.so");
    let bad_version = dir.join("libplug-bad-version.so");
    let bad_hash = dir.join("libplug-bad-hash.so");
    fs::copy(&plugin, &bad_sha).expect("copy bad sha plugin");
    fs::copy(&plugin, &bad_version).expect("copy bad version plugin");
    fs::copy(&plugin, &bad_hash).expect("copy bad hash plugin");

    let harness = dir.join("plugin_harness.c");
    fs::write(
        &harness,
        r#"#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct { const unsigned char *data; int64_t len; } View;
typedef struct { int64_t tag; void *payload; } Result;
typedef struct { int64_t code; void *message; } Error;

extern void tess_sha256_hex(const void *data, long len, char *out);
extern int tess_sha256_file(const char *path, char *out);
extern void *tess_plugin_open(const char *alias, const char *path, long abi_version,
                              const char *expected_hash, const char *expected_sha256);
extern void *tess_plugin_symbol(void *plugin, const char *name);
extern void *tess_plugin_error_result(void);

static int expect_error(void *value, long code) {
    if (value != NULL) return 0;
    Result *result = (Result *)tess_plugin_error_result();
    if (result == NULL || result->tag != 1) return 0;
    Error *error = (Error *)result->payload;
    if (error == NULL || error->code != code) return 0;
    return error->message != NULL;
}

int main(int argc, char **argv) {
    if (argc < 5) return 1;
    char out[65];
    tess_sha256_hex("", 0, out);
    if (strcmp(out, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855") != 0) return 2;
    tess_sha256_hex("abc", 3, out);
    if (strcmp(out, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") != 0) return 3;

    char hash[65];
    if (tess_sha256_file(argv[1], hash) != 1) return 4;

    void *plugin = tess_plugin_open("p", argv[1], 1, "abc", hash);
    if (plugin == NULL) return 5;
    int64_t (*add)(int64_t, int64_t) =
        (int64_t (*)(int64_t, int64_t))tess_plugin_symbol(plugin, "plugin_add");
    if (add == NULL || add(2, 3) != 5) return 6;
    if (tess_plugin_open("p", argv[1], 1, "abc", hash) != plugin) return 7;

    if (!expect_error(tess_plugin_open("p2", argv[2], 1, "abc",
        "0000000000000000000000000000000000000000000000000000000000000000"), 1105)) return 8;
    if (!expect_error(tess_plugin_open("p3", argv[3], 2, "abc", hash), 1103)) return 9;
    if (!expect_error(tess_plugin_open("p4", argv[4], 1, "nope", hash), 1103)) return 10;
    if (!expect_error(tess_plugin_open("p5", "./definitely-missing-tess-plugin.so", 1, "abc", NULL), 1101)) return 11;
    if (tess_plugin_symbol(plugin, "missing_symbol") != NULL) return 12;
    if (!expect_error(NULL, 1102)) return 13;

    return 0;
}
"#,
    )
    .expect("write plugin harness");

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

    let run = Command::new(&executable)
        .arg(&plugin)
        .arg(&bad_sha)
        .arg(&bad_version)
        .arg(&bad_hash)
        .output()
        .expect("run harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "plugin harness failed with status {:?}: stdout={} stderr={}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}
