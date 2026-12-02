//! Links the Tess compiler against the LLVM C API and embeds the Windows
//! program resources (icon and version information).
//!
//! The official LLVM Windows installer does not ship `llvm-config` or static
//! LLVM libraries; it only provides `LLVM-C.dll` together with its import
//! library `LLVM-C.lib`. `llvm-sys` therefore runs with `no-llvm-linking` and
//! this build script wires up the dynamic link explicitly.
//!
//! The LLVM prefix is resolved from `TESS_LLVM_PREFIX`, then
//! `LLVM_SYS_231_PREFIX`, and finally the default install location
//! `C:\Program Files\LLVM`.
//!
//! For MSVC targets the script also generates a `.rc` per binary (icon +
//! `VERSIONINFO`), compiles it with the `llvm-rc.exe` that ships with LLVM, and
//! passes the resulting `.res` to the linker.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Product metadata written into the Windows `VERSIONINFO` resource.
const PRODUCT_NAME: &str = "Tess Language";
const AUTHOR: &str = "delly-net";
/// Repository icon, relative to this crate.
const ICON_PATH: &str = "../design/icon/tess.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=TESS_LLVM_PREFIX");
    println!("cargo:rerun-if-env-changed=LLVM_SYS_231_PREFIX");

    let prefix = env::var_os("TESS_LLVM_PREFIX")
        .or_else(|| env::var_os("LLVM_SYS_231_PREFIX"))
        .map(PathBuf::from)
        .unwrap_or_else(default_llvm_prefix);

    if !cfg!(windows) {
        // Non-Windows platforms are expected to provide a normal LLVM install;
        // this milestone targets Windows first.
        println!("cargo:rustc-link-lib=dylib=LLVM-C");
        println!(
            "cargo:rustc-link-search=native={}",
            prefix.join("lib").display()
        );
        return;
    }

    let libdir = prefix.join("lib");
    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!("cargo:rustc-link-lib=dylib=LLVM-C");

    // Make `LLVM-C.dll` discoverable next to the binaries cargo produces so
    // `cargo run` and `cargo test` work without touching the user's PATH.
    copy_dll_next_to_binaries(&prefix.join("bin").join("LLVM-C.dll"));

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_windows_resources(&prefix);
    }
}

fn default_llvm_prefix() -> PathBuf {
    PathBuf::from(r"C:\Program Files\LLVM")
}

fn copy_dll_next_to_binaries(dll: &PathBuf) {
    let Ok(out_dir) = env::var("OUT_DIR") else {
        return;
    };
    let out_dir = PathBuf::from(out_dir);
    // `<target>/<profile>/build/<pkg>[/<hash>]/out` -> `<target>/<profile>`.
    // Cargo's internal nesting varies between versions, so locate the `build`
    // directory instead of counting ancestors.
    let Some(profile_dir) = out_dir
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(|path| path.parent())
    else {
        return;
    };

    for dir in [
        profile_dir.to_path_buf(),
        profile_dir.join("deps"),
        profile_dir.join("examples"),
    ] {
        let _ = fs::create_dir_all(&dir);
        let _ = fs::copy(dll, dir.join("LLVM-C.dll"));
    }
}

/// Generate, compile and link the icon + version resources for every binary.
fn embed_windows_resources(prefix: &Path) {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR is set by cargo for build scripts"),
    );
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let icon = manifest_dir.join(ICON_PATH);
    println!("cargo:rerun-if-changed={}", icon.display());
    assert!(
        icon.is_file(),
        "program icon not found: {} (expected at {ICON_PATH})",
        icon.display()
    );

    let llvm_rc = find_llvm_rc(prefix).unwrap_or_else(|| {
        panic!(
            "llvm-rc not found; it ships with LLVM 23.1. Looked in \
             `TESS_LLVM_PREFIX`, `LLVM_SYS_231_PREFIX`, {}, and PATH",
            default_llvm_prefix()
                .join("bin")
                .join("llvm-rc.exe")
                .display()
        )
    });

    // `llvm-rc` resolves quoted file names against the current directory, so
    // the icon is referenced by absolute path with forward slashes.
    let icon = icon
        .canonicalize()
        .unwrap_or_else(|_| icon.clone())
        .display()
        .to_string()
        .replace('\\', "/");

    let version = version_quadruple();
    let numeric = version.replace('.', ", ");

    for bin in ["tessc", "tess"] {
        let rc_path = out_dir.join(format!("{bin}.rc"));
        let res_path = out_dir.join(format!("{bin}.res"));
        let description = "Tess Language Compiler";

        fs::write(
            &rc_path,
            format!(
                r#"1 ICON "{icon}"

1 VERSIONINFO
 FILEVERSION {numeric}
 PRODUCTVERSION {numeric}
 FILEFLAGSMASK 0x3fL
 FILEFLAGS 0x0L
 FILEOS 0x40004L
 FILETYPE 0x1L
 FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "{AUTHOR}"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{bin}"
      VALUE "LegalCopyright", "Copyright (c) {AUTHOR}"
      VALUE "OriginalFilename", "{bin}.exe"
      VALUE "ProductName", "{PRODUCT_NAME}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
            ),
        )
        .unwrap_or_else(|err| panic!("cannot write {}: {err}", rc_path.display()));

        let status = Command::new(&llvm_rc)
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
            .unwrap_or_else(|err| panic!("failed to run {}: {err}", llvm_rc.display()));
        assert!(
            status.success(),
            "llvm-rc failed for {} (status {status})",
            rc_path.display()
        );

        // Per-binary so each `link.exe` invocation sees exactly one resource
        // file (two `ICON` resources with the same id would conflict).
        println!("cargo:rustc-link-arg-bin={bin}={}", res_path.display());
    }
}

/// Locate the `llvm-rc.exe` shipped with the configured LLVM install.
fn find_llvm_rc(prefix: &Path) -> Option<PathBuf> {
    let mut candidates = vec![prefix.join("bin").join("llvm-rc.exe")];
    for var in ["TESS_LLVM_PREFIX", "LLVM_SYS_231_PREFIX"] {
        if let Some(prefix) = env::var_os(var) {
            candidates.push(PathBuf::from(prefix).join("bin").join("llvm-rc.exe"));
        }
    }
    candidates.push(default_llvm_prefix().join("bin").join("llvm-rc.exe"));

    if let Some(candidate) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(candidate);
    }

    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let candidate = dir.join("llvm-rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Windows resources use four numeric components; pad the Cargo version.
fn version_quadruple() -> String {
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.2.11".to_string());
    let mut parts: Vec<String> = version.split('.').map(str::to_string).collect();
    parts.truncate(4);
    while parts.len() < 4 {
        parts.push("0".to_string());
    }
    parts.join(".")
}
