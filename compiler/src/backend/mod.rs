//! Machine-code backends for the target-independent MIR (v0.5 M19).
//!
//! The first implementation targets x86-64 System V (Linux) and emits AT&amp;T
//! assembly text. Assembly and linking are delegated to the GNU binutils
//! toolchain (`as`, `cc`); no LLVM component is involved.

pub mod x86_64;
