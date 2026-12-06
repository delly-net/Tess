//! M23D integration tests: bootstrap stage2/stage3 fixed point and the
//! full run-corpus baseline.
//!
//! The first M23D slice turns the already-reachable self-build into a
//! repeatable acceptance criterion:
//!
//! * `tessc` builds `compiler-tess` (stage1).
//! * stage1 builds the same module graph (stage2) and the two binaries must be
//!   byte-identical.
//! * stage2 builds the module graph again (stage3); stage2 and stage3 must be
//!   byte-identical (fixed point).
//!
//! The slice also records which fixtures under `compiler/tests/fixtures/run/`
//! the bootstrap compiler can build today. Ten fixtures are known gaps; the
//! baseline test lists them explicitly so a later slice that fixes one must
//! update the list instead of silently changing coverage.
//!
//! These tests are memory-heavy (about 2.8 GiB per self-build) and are meant to
//! run with `--test-threads=1`. The `SERIAL` lock keeps the two tests from
//! building stages concurrently even under the default test-thread count.

#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-m23d-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn runtime_archive() -> PathBuf {
    repo_root()
        .join("runtime")
        .join("prebuilt")
        .join("x86_64-unknown-linux-gnu")
        .join("libtessrt.a")
}

fn entry_point() -> PathBuf {
    repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess")
}

/// Build stage1 (`compiler-tess`) with the Rust reference compiler.
fn build_stage1() -> PathBuf {
    let dir = temp_dir("stage1");
    let output = dir.join("tess");
    let result = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(entry_point())
        .env("PATH", "")
        .output()
        .expect("run tessc build");
    assert!(
        result.status.success(),
        "stage1 build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    // The self-hosted link path consumes the prebuilt runtime archive; refresh
    // it so stage2/stage3 link against the same runtime as stage1.
    let result = Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("build-runtime")
        .output()
        .expect("run tessc build-runtime");
    assert!(
        result.status.success(),
        "runtime build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    output
}

/// Build one compiler stage with another stage, using only the self-developed
/// object writer plus `tess-link` (empty `PATH`, absolute tool paths).
fn build_with(compiler: &Path, source: &Path, output: &Path) -> Output {
    Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap build")
}

fn read(path: &Path, what: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("read {what} ({}): {error}", path.display()))
}

struct StagePaths {
    stage1: PathBuf,
    stage2: PathBuf,
    stage3: PathBuf,
}

fn stage_paths() -> &'static StagePaths {
    static PATHS: OnceLock<StagePaths> = OnceLock::new();
    PATHS.get_or_init(|| {
        let dir = temp_dir("stages");
        let stage1 = build_stage1();

        let stage2 = dir.join("tess-stage2");
        let result = build_with(&stage1, &entry_point(), &stage2);
        assert!(
            result.status.success(),
            "stage1 failed to build stage2:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            read(&stage1, "stage1"),
            read(&stage2, "stage2"),
            "stage1 and stage2 are not byte-identical"
        );

        let stage3 = dir.join("tess-stage3");
        let result = build_with(&stage2, &entry_point(), &stage3);
        assert!(
            result.status.success(),
            "stage2 failed to build stage3:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            read(&stage2, "stage2"),
            read(&stage3, "stage3"),
            "stage2 and stage3 are not byte-identical"
        );

        StagePaths {
            stage1,
            stage2,
            stage3,
        }
    })
}

fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run_version(compiler: &Path) -> String {
    let output = Command::new(compiler)
        .arg("--version")
        .env("PATH", "")
        .output()
        .expect("run --version");
    assert!(
        output.status.success(),
        "--version failed for {}:\n{}{}",
        compiler.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn run_diag_digest(compiler: &Path, source: &Path) -> Output {
    Command::new(compiler)
        .arg("--diag-digest")
        .arg(source)
        .env("PATH", "")
        .output()
        .expect("run --diag-digest")
}

#[test]
fn bootstrap_stage2_and_stage3_reach_fixed_point() {
    let _guard = serial();
    let paths = stage_paths();

    let stage1_version = run_version(&paths.stage1);
    let stage2_version = run_version(&paths.stage2);
    let stage3_version = run_version(&paths.stage3);
    assert_eq!(stage1_version, stage2_version, "stage1/stage2 version mismatch");
    assert_eq!(stage2_version, stage3_version, "stage2/stage3 version mismatch");
    assert!(
        stage1_version.contains("0.5.62.0"),
        "unexpected bootstrap version: {stage1_version:?}"
    );

    // The bootstrap must still accept its own module graph with zero
    // diagnostics; identical binaries must also agree on the digest output.
    let entry = entry_point();
    let stage2 = run_diag_digest(&paths.stage2, &entry);
    let stage3 = run_diag_digest(&paths.stage3, &entry);
    assert!(
        stage2.status.success(),
        "stage2 self-check failed:\n{}{}",
        String::from_utf8_lossy(&stage2.stdout),
        String::from_utf8_lossy(&stage2.stderr)
    );
    assert!(
        stage2.stdout.is_empty(),
        "stage2 self-check reported diagnostics:\n{}",
        String::from_utf8_lossy(&stage2.stdout)
    );
    assert_eq!(stage2.status.success(), stage3.status.success());
    assert_eq!(stage2.stdout, stage3.stdout);
    assert_eq!(stage2.stderr, stage3.stderr);
}

/// Fixtures the bootstrap compiler cannot build yet. Each entry is relative to
/// `compiler/tests/fixtures/run/` without the `.tess` extension. When a later
/// slice closes one of these gaps, remove it here — the baseline test then
/// requires the fixture to build successfully.
const KNOWN_UNSUPPORTED: &[&str] = &[
    "m3/array_value_semantics",
    "m3/arrays_for",
    "m3/enum_match",
    "m3/generic_trait",
    "m7/arrays_for",
    "m7/enum_match",
    "m7/float_char",
    "m7/generic_trait",
    "m7/lambda_unsafe",
    "ok/cast",
];

fn corpus_fixtures() -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read corpus dir {}: {error}", dir.display()))
            .map(|entry| entry.expect("corpus entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) == Some("err") {
                    continue;
                }
                walk(&path, base, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("tess") {
                let name = path
                    .strip_prefix(base)
                    .expect("fixture under corpus root")
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, path));
            }
        }
    }

    let base = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run");
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    out
}

#[test]
fn bootstrap_corpus_baseline_matches_stage2_and_stage3() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("corpus");

    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for (name, source) in corpus_fixtures() {
        let stem = name.replace('/', "-");
        let stage2_out = dir.join(format!("stage2-{stem}"));
        let stage2 = build_with(&paths.stage2, &source, &stage2_out);
        let stage3_out = dir.join(format!("stage3-{stem}"));
        let stage3 = build_with(&paths.stage3, &source, &stage3_out);

        assert_eq!(
            stage2.status.success(),
            stage3.status.success(),
            "stage2/stage3 disagree on `{name}`\nstage2 stderr:\n{}\nstage3 stderr:\n{}",
            String::from_utf8_lossy(&stage2.stderr),
            String::from_utf8_lossy(&stage3.stderr)
        );

        if stage2.status.success() {
            successes.push(name);
        } else {
            failures.push(name);
        }
    }

    successes.sort();
    failures.sort();
    let mut expected: Vec<String> = KNOWN_UNSUPPORTED.iter().map(|s| s.to_string()).collect();
    expected.sort();

    assert_eq!(
        failures, expected,
        "bootstrap corpus failure baseline changed; update KNOWN_UNSUPPORTED when a slice closes a gap"
    );
    assert_eq!(
        successes.len(),
        33,
        "expected 33 buildable run fixtures, got {}:\n{}",
        successes.len(),
        successes.join("\n")
    );
}
