//! `tess` — unified Tess CLI (alias of `tessc`).

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

use std::process::ExitCode;

fn main() -> ExitCode {
    tessc::cli::main()
}
