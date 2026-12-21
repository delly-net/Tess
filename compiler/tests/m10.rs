//! M10 integration tests: `tess.toml` contract, FFI validation and
//! deterministic ABI artifacts.

use std::fs;
use std::path::{Path, PathBuf};

use tessrc::abi;

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cdylib")
        .join(relative)
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "")
}

/// Replace the target triple and hash so goldens can be shared across hosts.
///
/// The contract hash covers `library.target`, so it differs between the
/// Windows and Linux hosts. Both the manifest's `"hash"` field and the header
/// comment carry that value; mask them together so the goldens stay portable.
fn normalize_target(text: &str) -> String {
    let mut out = String::new();
    for line in normalize(text).lines() {
        if line.trim_start().starts_with("\"target\":") {
            out.push_str(&" ".repeat(6));
            out.push_str("\"target\": \"<target>\",\n");
        } else if line.trim_start().starts_with("\"hash\":") {
            out.push_str(&" ".repeat(6));
            out.push_str("\"hash\": \"<hash>\"\n");
        } else if line.contains("/* abi-version:") && line.contains("hash: fnv1a64:") {
            out.push_str(&mask_header_hash(line));
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Mask the `fnv1a64` value inside the generated header's ABI comment.
fn mask_header_hash(line: &str) -> String {
    const MARKER: &str = "hash: fnv1a64:";
    let Some(start) = line.find(MARKER) else {
        return line.to_string();
    };
    let value_start = start + MARKER.len();
    let Some(end) = line[value_start..].find(' ').map(|offset| value_start + offset) else {
        return line.to_string();
    };
    let mut out = String::new();
    out.push_str(&line[..value_start]);
    out.push_str("<hash>");
    out.push_str(&line[end..]);
    out
}

struct Generated {
    exports: Vec<abi::ExportInfo>,
    structs: Vec<abi::StructLayout>,
    diagnostics: Vec<abi::AbiDiagnostic>,
    artifacts: abi::AbiArtifacts,
}

fn generate_case(dir: &str) -> Generated {
    let root = fixture(dir);
    let manifest_path = root.join("tess.toml");
    let manifest_source = fs::read_to_string(&manifest_path).expect("read manifest");
    let manifest_file = manifest_path.to_string_lossy().to_string();
    let (manifest, mut diagnostics) = abi::parse_manifest(&manifest_source, &manifest_file);
    let manifest = manifest.expect("manifest");
    let lib = manifest.lib.clone().expect("lib section");
    let source_path = abi::root_path(&root, &lib).expect("root source");
    let source_file = source_path.to_string_lossy().to_string();
    let source = fs::read_to_string(&source_path).expect("read source");
    let (outcome, _table) = tessrc::check_source_typed(&source);
    for diagnostic in &outcome.diagnostics {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: diagnostic.clone(),
            file: source_file.clone(),
            source: source.clone(),
        });
    }
    let (exports, structs, mut more) = abi::validate_lib(
        &manifest,
        &outcome.program,
        &manifest_file,
        &manifest_source,
        &source_file,
        &source,
    );
    diagnostics.append(&mut more);
    let artifacts = abi::generate_artifacts(&manifest, exports.clone(), structs.clone());
    Generated {
        exports,
        structs,
        diagnostics,
        artifacts,
    }
}

fn codes(generated: &Generated) -> Vec<(&'static str, u32, u32)> {
    generated
        .diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.diagnostic.code,
                diagnostic.diagnostic.span.start.line,
                diagnostic.diagnostic.span.start.column,
            )
        })
        .collect()
}

#[test]
fn math_golden_header_and_manifest() {
    let generated = generate_case("math");
    assert!(
        generated.diagnostics.is_empty(),
        "unexpected diagnostics: {:#?}",
        codes(&generated)
    );

    let expected_dir = fixture("math").join("expected");
    let expected_header = fs::read_to_string(expected_dir.join("math.h")).expect("expected header");
    let expected_json =
        fs::read_to_string(expected_dir.join("math.tessabi.json")).expect("expected manifest");
    let expected_preamble =
        fs::read_to_string(expected_dir.join("tess_abi.h")).expect("expected preamble");

    assert_eq!(
        normalize_target(&generated.artifacts.header),
        normalize_target(&expected_header)
    );
    assert_eq!(
        normalize_target(&generated.artifacts.manifest_json),
        normalize_target(&expected_json)
    );
    assert_eq!(
        normalize(&generated.artifacts.abi_header),
        normalize(&expected_preamble)
    );
}

#[test]
fn point_golden_header_manifest_and_layout() {
    let generated = generate_case("point");
    assert!(
        generated.diagnostics.is_empty(),
        "unexpected diagnostics: {:#?}",
        codes(&generated)
    );
    let expected_dir = fixture("point").join("expected");
    let expected_header = fs::read_to_string(expected_dir.join("point.h")).expect("header");
    let expected_json =
        fs::read_to_string(expected_dir.join("point.tessabi.json")).expect("manifest");
    assert_eq!(
        normalize_target(&generated.artifacts.header),
        normalize_target(&expected_header)
    );
    assert_eq!(
        normalize_target(&generated.artifacts.manifest_json),
        normalize_target(&expected_json)
    );
    assert_eq!(generated.structs.len(), 1);
    assert_eq!(generated.structs[0].name, "Point");
    assert_eq!(generated.structs[0].size, 16);
}

#[test]
fn artifacts_are_deterministic() {
    let first = generate_case("math");
    let second = generate_case("math");
    assert_eq!(first.artifacts.header, second.artifacts.header);
    assert_eq!(
        first.artifacts.manifest_json,
        second.artifacts.manifest_json
    );
    assert_eq!(first.artifacts.export_c, second.artifacts.export_c);
    assert_eq!(first.artifacts.info_c, second.artifacts.info_c);
}

#[test]
fn exports_are_sorted_and_symbols_valid() {
    let generated = generate_case("math");
    let names: Vec<&str> = generated
        .exports
        .iter()
        .map(|export| export.tess_name.as_str())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(generated
        .exports
        .iter()
        .all(|export| !export.symbol.starts_with("tess_abi_")));
}

#[test]
fn verify_accepts_generated_manifest_and_rejects_tampering() {
    let generated = generate_case("math");
    let outcome = abi::verify_manifest_json(&generated.artifacts.manifest_json);
    assert!(outcome.ok, "{}", outcome.message);

    let tampered = generated
        .artifacts
        .manifest_json
        .replace("\"abiVersion\": 1", "\"abiVersion\": 2");
    let outcome = abi::verify_manifest_json(&tampered);
    assert!(!outcome.ok);
    assert!(outcome.message.contains("hash mismatch"));
}

#[test]
fn diff_detects_no_change_and_changes() {
    let generated = generate_case("math");
    let same = abi::diff_manifests(
        &generated.artifacts.manifest_json,
        &generated.artifacts.manifest_json,
    )
    .expect("diff");
    assert!(same.differences.is_empty());

    let changed = generated
        .artifacts
        .manifest_json
        .replace("\"tessName\": \"add\"", "\"tessName\": \"add2\"");
    let diff = abi::diff_manifests(&generated.artifacts.manifest_json, &changed).expect("diff");
    assert!(!diff.differences.is_empty());
}

#[test]
fn negative_fixtures_report_expected_codes() {
    let cases = [
        ("err/not_pub", "E9001"),
        ("err/string_by_value", "E9002"),
        ("err/result_option", "E9002"),
        ("err/duplicate_symbol", "E9003"),
        ("err/bad_manifest", "E9004"),
        ("err/bad_plugin_manifest", "E9005"),
    ];
    for (dir, expected) in cases {
        let generated = generate_case(dir);
        assert!(
            generated
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.diagnostic.code == expected),
            "{dir} did not report {expected}: {:#?}",
            codes(&generated)
        );
    }
}
