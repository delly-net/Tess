//! Links the Tess compiler against the LLVM C API.
//!
//! The official LLVM Windows installer does not ship `llvm-config` or static
//! LLVM libraries; it only provides `LLVM-C.dll` together with its import
//! library `LLVM-C.lib`. `llvm-sys` therefore runs with `no-llvm-linking` and
//! this build script wires up the dynamic link explicitly.
//!
//! The LLVM prefix is resolved from `TESS_LLVM_PREFIX`, then
//! `LLVM_SYS_231_PREFIX`, and finally the default install location
//! `C:\Program Files\LLVM`.

use std::env;
use std::fs;
use std::path::PathBuf;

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
