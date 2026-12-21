//! Shared helpers for the v0.4 module-graph integration tests.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("v04_fixtures")
        .join(relative)
}

pub fn fixture_abs(relative: &str) -> PathBuf {
    fs::canonicalize(fixture(relative)).expect("canonical fixture path")
}

pub fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub fn output_of(command: &mut Command) -> (i32, String, String) {
    let output = command.output().expect("run tessrc");
    (
        output.status.code().unwrap_or(-1),
        normalize(&String::from_utf8_lossy(&output.stdout)),
        normalize(&String::from_utf8_lossy(&output.stderr)),
    )
}

/// `tessrc check --diagnostics=json <file>`; returns (exit, stdout+stderr).
pub fn check_json(path: &Path) -> (i32, String) {
    let (code, stdout, stderr) =
        output_of(tessrc().arg("check").arg("--diagnostics=json").arg(path));
    (code, format!("{stdout}{stderr}"))
}

pub fn check_with(args: &[&str], path: &Path) -> (i32, String) {
    let mut command = tessrc();
    command.arg("check");
    for arg in args {
        command.arg(arg);
    }
    command.arg(path);
    let (code, stdout, stderr) = output_of(&mut command);
    (code, format!("{stdout}{stderr}"))
}

pub fn run(path: &Path) -> (i32, String) {
    let (code, stdout, stderr) = output_of(tessrc().arg("run").arg(path));
    assert!(!stderr.is_empty() || code == 0, "run failed: {stderr}");
    (code, stdout)
}

pub fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-v04-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

pub fn has_code(text: &str, code: &str) -> bool {
    text.contains(&format!("\"code\":\"{code}\""))
}

pub fn has_human_code(text: &str, code: &str) -> bool {
    text.contains(&format!("error[{code}]"))
}

pub fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target");
    for entry in fs::read_dir(source).expect("read fixture dir") {
        let entry = entry.expect("directory entry");
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "tess") {
            fs::copy(&path, target.join(entry.file_name())).expect("copy fixture");
        }
    }
}
