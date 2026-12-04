//! `tess` — unified Tess CLI (alias of `tessc`).

use std::process::ExitCode;

fn main() -> ExitCode {
    tessc::cli::main()
}
