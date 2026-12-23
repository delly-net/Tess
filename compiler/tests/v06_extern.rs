//! v0.6.1: `extern fn` system-library declarations.
//!
//! The reference compiler parses `extern fn name(params) -> Ret;` (contextual
//! `extern`, no new keyword), checks the scalar FFI subset (`Int` / `Float64`,
//! plus `Unit` returns) with `E9002`, requires calls inside `unsafe` blocks
//! with `E4008`, lowers calls to the bare C symbol, and lets the self-hosted
//! linker import declared symbols from the platform system library
//! (`libc.so.6` on Linux, `kernel32.dll` on Windows).

#![cfg(all(
    target_arch = "x86_64",
    any(target_os = "linux", target_os = "windows")
))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v06-extern-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tessrc() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command.env("PATH", "");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

/// Human-readable `check` diagnostics are printed on stdout; include both
/// streams so the assertions do not depend on the stream split.
fn diagnostics(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        stderr(output)
    )
}

fn symbol_for_platform() -> &'static str {
    if cfg!(windows) {
        "GetCurrentProcessId"
    } else {
        "getpid"
    }
}

#[test]
fn extern_system_library_builds_and_runs() {
    let dir = temp_dir("run");
    let fixture = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join(if cfg!(windows) {
            "extern_windows.tess"
        } else {
            "extern_linux.tess"
        });
    let output = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&fixture)
        .output()
        .expect("run tessrc build");
    assert!(
        build.status.success(),
        "extern build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        stderr(&build)
    );
    let run = Command::new(&output).output().expect("run extern app");
    assert!(run.status.success(), "extern app failed: {}", stderr(&run));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "true true");
}

#[test]
fn extern_call_outside_unsafe_reports_e4008() {
    let dir = temp_dir("unsafe");
    let source = dir.join("outside.tess");
    let text = format!(
        "extern fn {}() -> Int;\nfn main() -> Unit {{\n    let value = {}();\n    return;\n}}\n",
        symbol_for_platform(),
        symbol_for_platform()
    );
    fs::write(&source, text).expect("write source");
    let output = tessrc()
        .arg("check")
        .arg(&source)
        .output()
        .expect("run tessrc check");
    assert!(!output.status.success());
    let message = diagnostics(&output);
    assert!(message.contains("E4008"), "missing E4008:\n{message}");
    assert!(
        message.contains("only allowed inside an `unsafe` block"),
        "unexpected message:\n{message}"
    );
}

#[test]
fn extern_signature_rejects_ffi_unsafe_types_and_generics() {
    let cases = [
        (
            "extern fn foo(text: String) -> Int;\nfn main() -> Unit { return; }\n",
            "FFI-unsafe type `String` in extern function `foo` parameter `text`",
        ),
        (
            "extern fn foo(flag: Int) -> Bool;\nfn main() -> Unit { return; }\n",
            "FFI-unsafe return type `Bool` in extern function `foo`",
        ),
        (
            "extern fn foo<T>(value: T) -> Int;\nfn main() -> Unit { return; }\n",
            "extern function `foo` must not be generic",
        ),
    ];
    for (index, (text, expected)) in cases.into_iter().enumerate() {
        let dir = temp_dir(&format!("sig-{index}"));
        let source = dir.join("bad.tess");
        fs::write(&source, text).expect("write source");
        let output = tessrc()
            .arg("check")
            .arg(&source)
            .output()
            .expect("run tessrc check");
        assert!(!output.status.success(), "case {index} unexpectedly passed");
        let message = diagnostics(&output);
        assert!(message.contains("E9002"), "case {index} missing E9002:\n{message}");
        assert!(
            message.contains(expected),
            "case {index} missing `{expected}`:\n{message}"
        );
    }
}

#[test]
fn extern_declaration_rejects_body() {
    let dir = temp_dir("body");
    let source = dir.join("body.tess");
    fs::write(
        &source,
        "extern fn foo() -> Int { return 1; }\nfn main() -> Unit { return; }\n",
    )
    .expect("write source");
    let output = tessrc()
        .arg("check")
        .arg(&source)
        .output()
        .expect("run tessrc check");
    assert!(!output.status.success());
    let message = diagnostics(&output);
    assert!(message.contains("E2007"), "missing E2007:\n{message}");
    assert!(
        message.contains("must end with `;`"),
        "unexpected message:\n{message}"
    );
}

#[test]
fn extern_call_lowers_to_bare_symbol_and_accepts_float64() {
    let dir = temp_dir("mir");
    let source = dir.join("float.tess");
    fs::write(
        &source,
        "extern fn scale(x: Float64) -> Float64;\nfn main() -> Unit {\n    var value: Float64 = 0.0;\n    unsafe { value = scale(1.5); };\n    print(format(\"{}\", value));\n    return;\n}\n",
    )
    .expect("write source");
    let output = dir.join("float");
    let build = tessrc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .output()
        .expect("run tessrc emit-mir");
    assert!(
        build.status.success(),
        "emit-mir failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        stderr(&build)
    );
    let mir = fs::read_to_string(output.with_extension("mir")).expect("read mir");
    assert!(
        mir.contains("call scale(") && mir.contains("-> f64"),
        "extern call does not use the bare C symbol / Float64:\n{mir}"
    );
    assert!(
        !mir.contains("tess_fn_scale"),
        "extern call must not use the tess_fn_ prefix:\n{mir}"
    );
}

fn fixture(name: &str) -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join(name)
}

fn third_party_fixture() -> PathBuf {
    fixture(if cfg!(windows) {
        "extern_lib_windows.tess"
    } else {
        "extern_lib_linux.tess"
    })
}

fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn third_party_library_builds_runs_and_embeds_library_names() {
    let dir = temp_dir("third-party");
    let source = third_party_fixture();
    let output = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    assert!(
        build.status.success(),
        "third-party extern build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        stderr(&build)
    );
    let bytes = fs::read(&output).expect("read built image");
    if cfg!(windows) {
        assert!(
            contains_bytes(&bytes, "user32.dll"),
            "PE import table does not name user32.dll"
        );
        assert!(
            contains_bytes(&bytes, "kernel32.dll"),
            "PE import table lost the default kernel32.dll import"
        );
    } else {
        assert!(
            contains_bytes(&bytes, "libm.so.6"),
            "ELF dynamic table does not name libm.so.6"
        );
        assert!(
            contains_bytes(&bytes, "libc.so.6"),
            "ELF dynamic table lost the default libc.so.6 dependency"
        );
    }
    let run = Command::new(&output).output().expect("run third-party extern app");
    assert!(run.status.success(), "third-party extern app failed: {}", stderr(&run));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "true true");
}

#[test]
fn third_party_library_lowers_to_bare_symbol() {
    let dir = temp_dir("third-party-mir");
    let source = third_party_fixture();
    let output = dir.join("mir");
    let build = tessrc()
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .output()
        .expect("run tessrc emit-mir");
    assert!(
        build.status.success(),
        "emit-mir failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        stderr(&build)
    );
    let mir = fs::read_to_string(output.with_extension("mir")).expect("read mir");
    let symbol = if cfg!(windows) { "GetDoubleClickTime" } else { "cos" };
    assert!(
        mir.contains("call ") && mir.contains(symbol),
        "third-party extern call does not use the bare C symbol:\n{mir}"
    );
    assert!(
        !mir.contains("tess_fn_GetDoubleClickTime") && !mir.contains("tess_fn_cos"),
        "third-party extern call must not use the tess_fn_ prefix:\n{mir}"
    );
}

#[test]
fn invalid_extern_library_reports_e9009() {
    let fixture_source = fixture("err_extern_bad_library.tess");
    let output = tessrc()
        .arg("check")
        .arg(&fixture_source)
        .output()
        .expect("run tessrc check");
    assert!(!output.status.success());
    let message = diagnostics(&output);
    assert!(message.contains("E9009"), "missing E9009:\n{message}");
    let occurrences = message.matches("E9009").count();
    assert!(
        occurrences >= 2,
        "expected two E9009 diagnostics for the fixture, got {occurrences}:\n{message}"
    );

    let bad_names = [".", "..", "a:b.so", "my lib.dll", "tab\tlib.so"];
    for (index, library) in bad_names.into_iter().enumerate() {
        let dir = temp_dir(&format!("bad-lib-{index}"));
        let source = dir.join("bad.tess");
        let text = format!(
            "extern \"{library}\" fn foo() -> Int;\nfn main() -> Unit {{ return; }}\n"
        );
        fs::write(&source, text).expect("write source");
        let output = tessrc()
            .arg("check")
            .arg(&source)
            .output()
            .expect("run tessrc check");
        assert!(!output.status.success(), "library `{library}` unexpectedly passed");
        let message = diagnostics(&output);
        assert!(
            message.contains("E9009"),
            "library `{library}` missing E9009:\n{message}"
        );
    }
}
