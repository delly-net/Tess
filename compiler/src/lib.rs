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
//! - M2: direct LLVM IR generation for the core subset (Int/Bool/String,
//!   functions, control flow) with an ARC-aware C runtime and `build`/`run`
//!   commands.
//! - M3: structs, enums, `match`, arrays/`for`, `Option`/`Result`/`?`, generic
//!   monomorphisation, static trait dispatch, a small standard library and
//!   `tess test`. See `codegen` and `cli`.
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
//!   the `--emit-mir`/`--no-link` CLI options. LLVM remains the default code
//!   generator until M19–M24 replace it.
//! - M10/M11 (v0.3): `tess.toml` export contracts, FFI-safe signature checks,
//!   deterministic `tess_abi.h` / `<name>.h` / `<name>.tessabi.json`
//!   generation, and cdylib code generation with a C ABI (see `abi`).

// The LLVM C API is linked dynamically. The official Windows LLVM package
// ships only `LLVM-C.dll` + `LLVM-C.lib`, so build.rs adds the library search
// path and this attribute propagates the link requirement to every binary that
// depends on this crate.
#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

/// Target initialisation wrappers that `llvm-sys` normally compiles from
/// `wrappers/target.c`. The official LLVM Windows installer ships neither the
/// C headers nor static libraries, so this crate supplies the wrappers itself
/// for the x86 target it supports (M2 targets x86_64).
#[cfg(windows)]
#[allow(dead_code)]
mod llvm_target_wrappers {
    use llvm_sys::prelude::LLVMBool;
    use llvm_sys::target::{
        LLVMInitializeX86AsmParser, LLVMInitializeX86AsmPrinter, LLVMInitializeX86Disassembler,
        LLVMInitializeX86Target, LLVMInitializeX86TargetInfo, LLVMInitializeX86TargetMC,
    };

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllTargetInfos() {
        LLVMInitializeX86TargetInfo();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllTargets() {
        LLVMInitializeX86Target();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllTargetMCs() {
        LLVMInitializeX86TargetMC();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllAsmPrinters() {
        LLVMInitializeX86AsmPrinter();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllAsmParsers() {
        LLVMInitializeX86AsmParser();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeAllDisassemblers() {
        LLVMInitializeX86Disassembler();
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeNativeTarget() -> LLVMBool {
        LLVMInitializeX86TargetInfo();
        LLVMInitializeX86Target();
        LLVMInitializeX86TargetMC();
        0
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeNativeAsmParser() -> LLVMBool {
        LLVMInitializeX86AsmParser();
        0
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeNativeAsmPrinter() -> LLVMBool {
        LLVMInitializeX86AsmPrinter();
        0
    }

    #[no_mangle]
    pub unsafe extern "C" fn LLVM_InitializeNativeDisassembler() -> LLVMBool {
        LLVMInitializeX86Disassembler();
        0
    }
}

pub mod abi;
pub mod ast;
pub mod check;
pub mod cli;
pub mod codegen;
pub mod dap;
pub mod diagnostic;
pub mod doc;
pub mod fmt;
pub mod json;
pub mod lexer;
pub mod lower;
pub mod mir;
pub mod module;
pub mod parser;
pub mod plugin;
pub mod span;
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
