//! `tessc` — Tess compiler driver.

use std::process::ExitCode;

fn main() -> ExitCode {
    tessc::cli::main()
}
