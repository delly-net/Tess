//! Tess compiler frontend (M0).
//!
//! M0 covers the lexical and syntactic layers described by
//! `design/grammar/基础语法.md`: a lexer, a recursive-descent parser that
//! produces an AST, and structured diagnostics (human readable and JSON
//! Lines). Name resolution, type checking, borrow checking and code
//! generation belong to later milestones (M1+).

pub mod ast;
pub mod check;
pub mod diagnostic;
pub mod json;
pub mod lexer;
pub mod parser;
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
    let mut outcome = check_source(source);
    if !has_errors(&outcome) {
        let semantic = check::check_program(&outcome.program);
        outcome.diagnostics.extend(semantic);
        sort_diagnostics(&mut outcome.diagnostics);
    }
    outcome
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
