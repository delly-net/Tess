//! Build script for the Tess compiler.
//!
//! The compiler no longer links against LLVM: code generation produces x86-64
//! assembly and the GNU toolchain (`as` + `cc`) assembles and links it. The
//! previous Windows icon/`VERSIONINFO` embedding used `llvm-rc`, which was
//! removed together with the LLVM dependency; resources are now compiled by the
//! self-hosted `tessc res` / `tess-res` (v0.5 M22L).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/runtime.c");
}
