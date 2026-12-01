//! Integration tests for the M0 frontend and the `tessc` CLI.

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn read_fixture(relative: &str) -> String {
    fs::read_to_string(fixture(relative)).expect("fixture should exist")
}

#[test]
fn ok_fixtures_parse_without_diagnostics() {
    let dir = fixture("ok");
    let mut checked = 0usize;

    for entry in fs::read_dir(&dir).expect("ok fixture directory") {
        let path = entry.expect("directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tess") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read fixture");
        let outcome = tessc::check_source(&source);
        assert!(
            outcome.diagnostics.is_empty(),
            "{} produced diagnostics: {:?}",
            path.display(),
            outcome.diagnostics
        );
        assert!(
            !outcome.program.decls.is_empty(),
            "{} parsed to an empty program",
            path.display()
        );
        checked += 1;
    }

    assert!(
        checked >= 7,
        "expected at least 7 ok fixtures, found {checked}"
    );
}

#[test]
fn err_fixtures_report_expected_codes() {
    let cases: &[(&str, &str)] = &[
        ("err/missing_semi.tess", "E2001"),
        ("err/unterminated_string.tess", "E1002"),
        ("err/invalid_char.tess", "E1001"),
        ("err/if_no_paren.tess", "E2009"),
        ("err/chain_compare.tess", "E2011"),
        ("err/missing_brace.tess", "E2002"),
        ("err/invalid_escape.tess", "E1003"),
        ("err/bad_number.tess", "E1004"),
    ];

    for (file, expected) in cases {
        let source = read_fixture(file);
        let outcome = tessc::check_source(&source);
        let codes: Vec<_> = outcome.diagnostics.iter().map(|d| d.code).collect();
        assert!(
            codes.contains(expected),
            "{file}: expected {expected}, got {codes:?}"
        );
    }
}

#[test]
fn diagnostics_are_sorted_by_position() {
    let source = read_fixture("err/invalid_char.tess");
    let outcome = tessc::check_source(&source);
    assert!(
        outcome.diagnostics.len() > 1,
        "fixture should have several diagnostics"
    );

    let mut sorted = outcome.diagnostics.clone();
    tessc::sort_diagnostics(&mut sorted);
    assert_eq!(
        outcome.diagnostics, sorted,
        "check_source must sort diagnostics"
    );

    for pair in outcome.diagnostics.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert!(
            (a.span.start.line, a.span.start.column) <= (b.span.start.line, b.span.start.column),
            "diagnostics out of order: {a:?} then {b:?}"
        );
    }
}

#[test]
fn diagnostics_json_is_single_line_and_structured() {
    let source = read_fixture("err/missing_semi.tess");
    let outcome = tessc::check_source(&source);
    let diagnostic = outcome.diagnostics.first().expect("diagnostic");

    let json = diagnostic.to_json("err/missing_semi.tess");
    assert!(
        !json.contains('\n'),
        "JSON Lines entries must be single-line"
    );
    assert!(json.starts_with('{') && json.ends_with('}'));

    for key in [
        "\"code\"",
        "\"severity\"",
        "\"message\"",
        "\"span\"",
        "\"notes\"",
        "\"fixes\"",
        "\"file\"",
    ] {
        assert!(json.contains(key), "missing {key} in {json}");
    }
}

#[test]
fn human_render_includes_location_and_caret() {
    let source = read_fixture("err/missing_semi.tess");
    let outcome = tessc::check_source(&source);
    let rendered = outcome
        .diagnostics
        .first()
        .expect("diagnostic")
        .render_human("err/missing_semi.tess", &source);

    assert!(rendered.contains("E2001"), "{rendered}");
    assert!(rendered.contains("-->"), "{rendered}");
    assert!(rendered.contains('^'), "{rendered}");
}

#[test]
fn types_ok_fixtures_pass_semantic_checks() {
    let dir = fixture("types/ok");
    let mut checked = 0usize;

    for entry in fs::read_dir(&dir).expect("types/ok fixture directory") {
        let path = entry.expect("directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tess") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read fixture");
        let outcome = tessc::check_source_full(&source);
        assert!(
            outcome.diagnostics.is_empty(),
            "{} produced diagnostics: {:?}",
            path.display(),
            outcome.diagnostics
        );
        checked += 1;
    }

    assert!(
        checked >= 7,
        "expected at least 7 typed ok fixtures, found {checked}"
    );
}

#[test]
fn types_err_fixtures_report_expected_codes() {
    let cases: &[(&str, &str)] = &[
        ("types/err/undefined_name.tess", "E3001"),
        ("types/err/duplicate_def.tess", "E3003"),
        ("types/err/type_mismatch.tess", "E4001"),
        ("types/err/wrong_arity.tess", "E4002"),
        ("types/err/ambiguous.tess", "E4003"),
        ("types/err/unknown_field.tess", "E4005"),
        ("types/err/unknown_method.tess", "E4006"),
        ("types/err/missing_field.tess", "E4007"),
        ("types/err/not_callable.tess", "E4009"),
        ("types/err/bound_violation.tess", "E4010"),
        ("types/err/immutable_assign.tess", "E5002"),
        ("types/err/mutable_borrow_conflict.tess", "E5001"),
        ("types/err/ref_in_return.tess", "E5003"),
        ("types/err/non_exhaustive_match.tess", "E6001"),
    ];

    for (file, expected) in cases {
        let source = read_fixture(file);
        let outcome = tessc::check_source_full(&source);
        let codes: Vec<_> = outcome.diagnostics.iter().map(|d| d.code).collect();
        assert!(
            codes.contains(expected),
            "{file}: expected {expected}, got {codes:?}"
        );
    }
}

#[test]
fn full_check_adds_semantic_diagnostics() {
    let source = "fn main() -> Unit {\n    print(missing_name);\n    return;\n}\n";

    let syntax_only = tessc::check_source(source);
    assert!(
        syntax_only.diagnostics.is_empty(),
        "syntax-only check should not report semantic errors"
    );

    let full = tessc::check_source_full(source);
    assert!(full
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "E3001"));
}

#[test]
fn cli_reports_errors_and_exit_codes() {
    let ok = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("check")
        .arg(fixture("ok/hello.tess"))
        .output()
        .expect("run tessc");
    assert_eq!(ok.status.code(), Some(0), "{:?}", ok);

    let err = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("check")
        .arg("--diagnostics=json")
        .arg(fixture("err/missing_semi.tess"))
        .output()
        .expect("run tessc");
    assert_eq!(err.status.code(), Some(1), "{:?}", err);

    let stdout = String::from_utf8(err.stdout).expect("utf-8 stdout");
    assert!(!stdout.trim().is_empty());
    for line in stdout.lines() {
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "not a JSON line: {line}"
        );
    }

    let typed = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("check")
        .arg(fixture("types/err/undefined_name.tess"))
        .output()
        .expect("run tessc");
    assert_eq!(typed.status.code(), Some(1), "{:?}", typed);

    let syntax_only = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("check")
        .arg("--syntax-only")
        .arg(fixture("types/err/undefined_name.tess"))
        .output()
        .expect("run tessc");
    assert_eq!(syntax_only.status.code(), Some(0), "{:?}", syntax_only);
}
