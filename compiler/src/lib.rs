//! Tess compiler: M0 frontend, M1 semantic checks, M2/M3 native code generation,
//! M4 toolchain (DWARF, structured panics, DAP, `fmt`, `doc`).
//! - M5: copy-on-write dynamic arrays with buffer reclamation and the Tess
//!   bootstrap frontend under `compiler-tess/` (verified by `tests/m5.rs`).
//!
//! - M0: lexer, recursive-descent parser, AST and structured diagnostics
//!   (human readable and JSON Lines).
//! - M1: name resolution, HM type inference/checking, generics/traits, match
//!   exhaustiveness and conservative borrow/mutability checks. Also exports the
//!   expression type table consumed by code generation.
//! - M2: native code generation for the core subset (Int/Bool/String,
//!   functions, control flow) with an ARC-aware C runtime and `build`/`run`
//!   commands.
//! - M3: structs, enums, `match`, arrays/`for`, `Option`/`Result`/`?`, generic
//!   monomorphisation, static trait dispatch, a small standard library and
//!   `tessrc test`. See `codegen` and `cli`.
//! - M4: DWARF line tables, structured runtime panic reports, a `lldb-dap`
//!   proxy (`dap`), canonical formatting (`fmt`), documentation generation
//!   (`doc`) and the CLI-oriented standard library subset.
//! - M5: copy-on-write dynamic arrays with buffer reclamation, `String +`
//!   concatenation / `chars()`, and the Tess bootstrap frontend under
//!   `compiler-tess/` (verified by `tests/m5.rs`).
//! - M13–M17 (v0.4): relative-path file imports, a static module graph,
//!   cross-module `pub` visibility and type identity, and configurable
//!   standard library roots (see `module`).
//! - M18 (v0.5): a target-independent MIR with an SSA verifier and a
//!   deterministic printer (see `mir`), AST-to-MIR lowering (see `lower`), and
//!   the `--emit-mir`/`--no-link` CLI options.
//! - M19 (v0.5): a self-hosted x86-64 System V assembly backend (see
//!   `backend`), used by `codegen` together with GNU `as` and the system C
//!   compiler. LLVM (`inkwell`/`llvm-sys`/`clang`) is no longer a dependency.
//! - M20 (v0.5): a self-hosted assembler (see `asm`) and ELF64/COFF x64
//!   object writers/readers (see `obj`), exposed through `--emit-obj` and
//!   `tess-objdump`.
//! - M10/M11 (v0.3): `tess.toml` export contracts, FFI-safe signature checks,
//!   deterministic `tess_abi.h` / `<name>.h` / `<name>.tessabi.json`
//!   generation, and cdylib code generation with a C ABI (see `abi`).
//!
//! Backend coverage is intentionally narrower than the previous LLVM path:
//! features the MIR lowering does not model (generics, dynamic trait dispatch,
//! closures) and remaining migration items fail with explicit `E4008`/`E4020`
//! errors. `?` propagation, `Result<Unit, Error>` main,
//! cdylib/plugin builds, the `tessrc test` runner, DWARF debugging and static
//! ELF ABI verification (`abi verify --library`, no C compiler) are supported
//! on Linux x86-64 (M22C–M22I), M22J adds Windows x64 PE32+ executable linking
//! from COFF objects/archives (`tess-link --target x86_64-pc-windows-msvc`),
//! M22K adds `--shared` PE32+ DLL output with an `.edata` export directory; M22L adds the self-hosted `tess-res` resource compiler (`ICON`/`VERSIONINFO`), whose COFF `.rsrc` object the PE linker merges and publishes through the resource data directory; M22M adds Win64 ABI support to the x86-64 emitter and the Windows platform/start shims (`runtime/platform/windows`), so the default `build`/`run`/`test` path assembles with the self-hosted encoder and links PE32+ executables against `tessrt.lib`; M22Q extends cdylib code generation to Windows x64 (Win64 view-by-reference parameters, hidden-sret `tess_abi_*` views, CRT-free `setjmp`/`longjmp` panic boundary in `runtime/platform/windows/ffi_guard.s`); M22R completes the Windows x64 plugin runtime (`runtime/platform/windows/plugin_os.s` with `LoadLibraryW`/`GetProcAddress`/`FormatMessageW`, `plugin.obj`/`plugin_os.obj` in `tessrt.lib`) and the Win64 plugin bridge in `bridge.rs` (view-by-reference marshalling, Win64 helper assembly) (Windows debug info still fails closed with `E4020`).

pub mod abi;
pub mod asm;
pub mod ast;
pub mod backend;
pub mod bridge;
pub mod cdylib;
pub mod check;
pub mod cli;
pub mod codegen;
pub mod dap;
pub mod debug;
pub mod diagnostic;
pub mod doc;
pub mod fmt;
pub mod json;
pub mod lexer;
pub mod link;
pub mod lower;
pub mod mir;
pub mod module;
pub mod obj;
pub mod parser;
pub mod plugin;
pub mod res;
pub mod span;
pub mod target;
pub mod tlb;
pub mod token;
pub mod ty;

use diagnostic::Diagnostic;

/// Result of running the M0 frontend over a single source file.
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    /// Parsed program. Partial on errors (the parser recovers where possible).
    pub program: ast::Program,
    /// Lexical and syntactic diagnostics, sorted by source position.
    pub diagnostics: Vec<Diagnostic>,
}

/// Lex and parse a Tess source file.
pub fn check_source(source: &str) -> CheckOutcome {
    let (tokens, diagnostics) = lexer::lex(source);
    let mut parser = parser::Parser::new(tokens, diagnostics);
    let program = parser.parse_program();
    let mut diagnostics = parser.into_diagnostics();
    sort_diagnostics(&mut diagnostics);
    CheckOutcome {
        program,
        diagnostics,
    }
}

/// Lex, parse and run the M1 semantic checks over a Tess source file.
///
/// Semantic analysis only runs when the source parsed without errors, so that
/// syntax recover placeholders do not produce misleading type diagnostics.
pub fn check_source_full(source: &str) -> CheckOutcome {
    check_source_typed(source).0
}

/// Like [`check_source_full`], but also returns the expression type table that
/// M3 code generation consumes.
pub fn check_source_typed(source: &str) -> (CheckOutcome, check::TypeTable) {
    let mut outcome = check_source(source);
    if has_errors(&outcome) {
        return (outcome, check::TypeTable::default());
    }
    let (semantic, table) = check::check_program_typed(&outcome.program);
    outcome.diagnostics.extend(semantic);
    sort_diagnostics(&mut outcome.diagnostics);
    (outcome, table)
}

/// Deterministic diagnostic ordering: by line, then column, then code.
pub fn sort_diagnostics(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by_key(|d| (d.span.start.line, d.span.start.column, d.code));
}

/// True when the outcome contains at least one error-severity diagnostic.
pub fn has_errors(outcome: &CheckOutcome) -> bool {
    outcome
        .diagnostics
        .iter()
        .any(|d| matches!(d.severity, diagnostic::Severity::Error))
}
