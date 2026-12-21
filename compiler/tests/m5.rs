//! Integration tests for M5: copy-on-write arrays, buffer reclamation and the
//! Tess bootstrap frontend (`compiler-tess`). Native-execution tests require
//! an x86-64 Linux/Windows host; other hosts skip them (v0.5 M24).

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

/// v0.5 M24: the self-hosted MIR backend supports x86-64 Linux and Windows.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-m5-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_fixture(relative: &str) -> (i32, String) {
    let path = fixture(relative);
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("run fixture");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
    )
}

#[test]
fn cow_arrays_keep_value_semantics_and_reclaim() {
    let (code, stdout) = run_fixture("run/m5/cow_array.tess");
    assert_eq!(code, 0);
    assert_eq!(stdout, "0,99,111\n4,5\n1 42\n54\n");

    let (code, stdout) = run_fixture("run/m5/cow_strings.tess");
    assert_eq!(code, 0);
    assert_eq!(stdout, "2 3 a z\nabc\naq\ny\n");

    let (code, stdout) = run_fixture("run/m5/array_reassign.tess");
    assert_eq!(code, 0);
    assert_eq!(stdout, "abc\n2\n150\n");

    let (code, stdout) = run_fixture("run/m5/array_alias.tess");
    assert_eq!(code, 0);
    assert_eq!(stdout, "abc\n6 a z\n7 z\n");

    let (code, stdout) = run_fixture("run/m5/bench_arrays.tess");
    assert_eq!(code, 0);
    assert_eq!(stdout, "20024750\n");
}

/// v0.4: the bootstrap sources are a module graph; `90_main.tess` is its root.
fn bootstrap_entry() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess")
}

fn build_bootstrap() -> Option<(PathBuf, PathBuf)> {
    if !native_backend_available() {
        eprintln!("skipping bootstrap test: unsupported host");
        return None;
    }
    let dir = temp_dir("bootstrap");
    let entry = bootstrap_entry();
    let executable = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
    let output = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&entry)
        .output()
        .expect("build bootstrap frontend");
    assert!(
        output.status.success(),
        "bootstrap build failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some((executable, entry))
}

type Digest = (String, u32, u32, u32, u32);

fn reference_digest(path: &Path) -> Vec<Digest> {
    let source = fs::read_to_string(path).expect("read fixture");
    tessrc::check_source(&source)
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
fn bootstrap_matches_reference_on_fixture_corpus() {
    let Some((executable, combined_path)) = build_bootstrap() else {
        return;
    };

    let mut files = Vec::new();
    collect_fixtures(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
        &mut files,
    );
    files.sort();
    assert!(files.len() >= 60, "expected the syntax corpus");

    for file in &files {
        let expected = reference_digest(file);
        let actual = bootstrap_digest(&executable, file, true);
        assert_eq!(
            actual,
            expected,
            "diagnostic mismatch for {}",
            file.display()
        );
    }

    // Self-bootstrap check: the frontend must accept its own module graph,
    // matching the reference implementation's clean parse.
    let loaded = tessrc::module::load_graph(&combined_path, &Default::default())
        .expect("load bootstrap graph");
    assert!(
        loaded.diagnostics.is_empty(),
        "reference found syntax errors in bootstrap sources: {:?}",
        loaded.diagnostics
    );
    assert!(
        bootstrap_digest(&executable, &combined_path, true).is_empty(),
        "bootstrap frontend found syntax errors in its own source"
    );
}

#[test]
fn bootstrap_emits_structured_json_lines() {
    let Some((executable, _)) = build_bootstrap() else {
        return;
    };
    let path = fixture("err/chain_compare.tess");
    let output = Command::new(&executable)
        .arg("--diagnostics=json")
        .arg(&path)
        .output()
        .expect("run bootstrap frontend");
    assert_eq!(output.status.code(), Some(1));
    let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    for line in lines {
        assert!(line.starts_with("{\"code\":\"E"), "line: {line}");
        assert!(line.contains("\"severity\":\"error\""));
        assert!(line.contains("\"span\":{\"file\":"));
        assert!(line.ends_with("\"notes\":[],\"fixes\":[]}"));
    }
}
