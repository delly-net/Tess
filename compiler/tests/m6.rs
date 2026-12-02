//! Integration tests for M6: semantic checking in the Tess bootstrap frontend.
//!
//! The bootstrap `tess` binary now runs name resolution, type inference,
//! mutability/borrow checks and match exhaustiveness by default. These tests
//! compare its `(code, start, end)` digests with the Rust reference checker on
//! `tests/fixtures/semantics/**` and verify `--syntax-only` still opts out.

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn clang_available() -> bool {
    tessc::codegen::find_clang().is_some()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m6-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn bootstrap_sources() -> String {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("compiler-tess")
        .join("src");
    let mut files: Vec<PathBuf> = fs::read_dir(&src_dir)
        .expect("read compiler-tess/src")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "tess"))
        .collect();
    files.sort();
    let mut combined = String::new();
    for file in files {
        combined.push_str(&fs::read_to_string(&file).expect("read bootstrap source"));
        combined.push('\n');
    }
    combined
}

fn build_bootstrap() -> Option<(PathBuf, PathBuf)> {
    if !clang_available() {
        eprintln!("skipping bootstrap test: clang not found");
        return None;
    }
    let dir = temp_dir("bootstrap");
    let combined_path = dir.join("tessc_tess.tess");
    fs::write(&combined_path, bootstrap_sources()).expect("write combined source");
    let executable = dir.join(if cfg!(windows) { "tess.exe" } else { "tess" });
    let output = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&combined_path)
        .output()
        .expect("build bootstrap frontend");
    assert!(
        output.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some((executable, combined_path))
}

type Digest = (String, u32, u32, u32, u32);

fn reference_digest(path: &Path) -> Vec<Digest> {
    let source = fs::read_to_string(path).expect("read fixture");
    tessc::check_source_full(&source)
        .diagnostics
        .iter()
        .map(|diag| {
            (
                diag.code.to_string(),
                diag.span.start.line,
                diag.span.start.column,
                diag.span.end.line,
                diag.span.end.column,
            )
        })
        .collect()
}

fn bootstrap_digest(executable: &Path, path: &Path, syntax_only: bool) -> Vec<Digest> {
    let mut command = Command::new(executable);
    if syntax_only {
        command.arg("--syntax-only");
    }
    let output = command
        .arg("--diag-digest")
        .arg(path)
        .output()
        .expect("run bootstrap frontend");
    normalize(&String::from_utf8_lossy(&output.stdout))
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() != 5 {
                return None;
            }
            Some((
                parts[0].to_string(),
                parts[1].parse().ok()?,
                parts[2].parse().ok()?,
                parts[3].parse().ok()?,
                parts[4].parse().ok()?,
            ))
        })
        .collect()
}

fn collect_fixtures(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_fixtures(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "tess") {
            out.push(path);
        }
    }
}

#[test]
fn bootstrap_matches_reference_on_semantic_corpus() {
    let Some((executable, combined_path)) = build_bootstrap() else {
        return;
    };

    let mut files = Vec::new();
    collect_fixtures(&fixture("semantics"), &mut files);
    files.sort();
    assert!(files.len() >= 27, "expected the semantic corpus");

    let mut errors_seen = 0;
    for file in &files {
        let expected = reference_digest(file);
        let actual = bootstrap_digest(&executable, file, false);
        assert_eq!(
            actual,
            expected,
            "semantic diagnostic mismatch for {}",
            file.display()
        );
        if !expected.is_empty() {
            errors_seen += 1;
            assert!(
                expected.iter().all(|diag| diag.0.starts_with('E')
                    && diag.0.as_str() >= "E3000"
                    && diag.0.as_str() < "E7000"),
                "error fixtures must exercise E3xxx-E6xxx: {} -> {expected:?}",
                file.display()
            );
        }
    }
    assert!(errors_seen >= 20, "expected semantic error coverage");

    // Self-bootstrap: the frontend must accept its own concatenated source
    // with the full (syntactic + semantic) reference pipeline.
    assert!(
        reference_digest(&combined_path).is_empty(),
        "reference found diagnostics in bootstrap sources"
    );
    assert!(
        bootstrap_digest(&executable, &combined_path, false).is_empty(),
        "bootstrap frontend found diagnostics in its own source"
    );
}

#[test]
fn duplicate_semantic_diagnostics_are_deduplicated() {
    let Some((executable, _)) = build_bootstrap() else {
        return;
    };
    // `impl Missing` resolves its self type twice (collection + body check);
    // the reference dedups the identical E3004, and so must the bootstrap.
    let path = fixture("semantics/err/impl_unknown_self.tess");
    let expected = reference_digest(&path);
    assert_eq!(
        expected.len(),
        1,
        "reference should deduplicate: {expected:?}"
    );
    let actual = bootstrap_digest(&executable, &path, false);
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 1, "bootstrap must deduplicate: {actual:?}");
}

#[test]
fn syntax_only_skips_semantic_checks() {
    let Some((executable, _)) = build_bootstrap() else {
        return;
    };
    let path = fixture("semantics/err/immutable_assign.tess");
    assert!(
        !reference_digest(&path).is_empty(),
        "fixture must fail the full pipeline"
    );
    let actual = bootstrap_digest(&executable, &path, true);
    assert!(
        actual.is_empty(),
        "--syntax-only must not emit semantic diagnostics: {actual:?}"
    );
}
