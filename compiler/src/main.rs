//! `tessrc` — Tess Rust reference compiler driver.

use std::process::ExitCode;

/// The checker/parser recurse over the full expression tree. The bootstrap
/// module graph (`compiler-tess/src/90_main.tess`) is large enough that the
/// default 8 MiB main-thread stack sits at the edge; run the driver on a
/// dedicated thread with generous headroom.
const DRIVER_STACK_BYTES: usize = 64 * 1024 * 1024;

fn main() -> ExitCode {
    std::thread::Builder::new()
        .name("tessrc".to_string())
        .stack_size(DRIVER_STACK_BYTES)
        .spawn(tessrc::cli::main)
        .expect("spawn tessrc driver thread")
        .join()
        .unwrap_or_else(|_| ExitCode::from(2))
}
