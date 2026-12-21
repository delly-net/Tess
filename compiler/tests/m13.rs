//! v0.4 M13: file-import syntax, module graph loading, path validation,
//! cycle detection, alias conflicts and `fmt` idempotence.

mod common;

use std::fs;

use common::*;

#[test]
fn file_import_parses_and_checks() {
    let (code, output) = check_json(&fixture("ok/basic/main.tess"));
    assert_eq!(code, 0, "{output}");
}

#[test]
fn relative_paths_are_validated() {
    for (fixture_path, message) in [
        ("err/missing/main.tess", "not found"),
        ("err/absolute/main.tess", "absolute"),
        ("err/no_ext/main.tess", ".tess"),
    ] {
        let (code, output) = check_json(&fixture(fixture_path));
        assert_eq!(code, 1, "{fixture_path}: {output}");
        assert!(has_code(&output, "E3005"), "{fixture_path}: {output}");
        assert!(
            output.to_lowercase().contains(message),
            "{fixture_path}: {output}"
        );
        assert!(
            output.contains("\"line\":1,\"column\":8"),
            "{fixture_path} should point at the path: {output}"
        );
    }
}

#[test]
fn backslash_paths_offer_a_fix() {
    let (code, output) = check_json(&fixture("err/backslash/main.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3005"), "{output}");
    assert!(output.contains("\"kind\":\"replace\""), "{output}");
    assert!(output.contains("../util.tess"), "{output}");
}

#[test]
fn cycles_are_reported() {
    for fixture_path in ["err/cycle/main.tess", "err/self_cycle/main.tess"] {
        let (code, output) = check_json(&fixture(fixture_path));
        assert_eq!(code, 1, "{fixture_path}: {output}");
        assert!(has_code(&output, "E3007"), "{fixture_path}: {output}");
    }
    let (_, output) = check_json(&fixture("err/cycle/main.tess"));
    assert!(output.contains("cycle:"), "{output}");
    assert!(output.contains("main.tess"), "{output}");
    assert!(output.contains("a.tess"), "{output}");
    assert!(output.contains("b.tess"), "{output}");
}

#[test]
fn duplicate_aliases_are_rejected() {
    let (code, output) = check_json(&fixture("err/dup_alias/main.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3008"), "{output}");
    assert!(
        output.contains("\"line\":2,\"column\":20"),
        "span must point at the second alias: {output}"
    );
}

#[test]
fn re_exports_are_rejected() {
    let (code, output) = check_json(&fixture("err/pub_import/main.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3005"), "{output}");
}

#[test]
fn syntax_only_does_not_load_imports() {
    let (code, output) = check_with(&["--syntax-only"], &fixture("err/missing/main.tess"));
    assert_eq!(code, 0, "{output}");
    assert!(
        output.trim().is_empty() || output.contains("no errors"),
        "{output}"
    );
}

#[test]
fn fmt_normalizes_file_imports_and_is_idempotent() {
    let dir = temp_dir("fmt");
    let target = dir.join("modules.tess");
    fs::copy(fixture("fmt/modules.tess"), &target).expect("copy fixture");

    let (code, _, stderr) = output_of(tessrc().arg("fmt").arg(&target));
    assert_eq!(code, 0, "{stderr}");
    let formatted = normalize(&fs::read_to_string(&target).expect("read formatted"));
    let expected = normalize(
        &fs::read_to_string(fixture("fmt/modules.expected.tess")).expect("read expected"),
    );
    assert_eq!(formatted, expected);

    let (code, _, stderr) = output_of(tessrc().arg("fmt").arg(&target));
    assert_eq!(code, 0, "{stderr}");
    let again = normalize(&fs::read_to_string(&target).expect("read formatted"));
    assert_eq!(again, formatted, "fmt must be idempotent");

    let _ = fs::remove_dir_all(&dir);
}
