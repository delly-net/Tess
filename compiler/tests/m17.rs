//! v0.4 M17: configurable standard library roots, ambiguity handling and the
//! `tess stdlib` inspection command.

mod common;

use std::path::Path;

use common::*;
use tessc::check;
use tessc::codegen::{generate_llvm_typed_with, CodegenOptions};
use tessc::module;

fn roots(dirs: &[&Path]) -> module::StdlibRoots {
    module::StdlibRoots {
        dirs: dirs.iter().map(|dir| dir.to_path_buf()).collect(),
        source: module::StdlibRootSource::Cli,
    }
}

fn ir_with(path: &Path, roots: &module::StdlibRoots) -> String {
    let loaded = module::load_graph(path, roots).expect("load graph");
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let (diagnostics, table) = check::check_program_typed(&loaded.graph.lowered);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let options = CodegenOptions {
        source_file: path.to_string_lossy().to_string(),
        module_ids: loaded.graph.module_ids.clone(),
        ..CodegenOptions::default()
    };
    generate_llvm_typed_with(&loaded.graph.lowered, "program", &table, &options)
        .expect("generate IR")
}

#[test]
fn missing_stdlib_module_reports_e3005_without_roots() {
    let (code, output) = check_json(&fixture("stdlib/main/missing.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3005"), "{output}");
    assert!(output.contains("no standard library root"), "{output}");
}

#[test]
fn configured_root_resolves_and_runs() {
    let root_a = fixture_abs("stdlib/root_a");
    let (code, output) = check_with(
        &["--stdlib-dir", root_a.to_str().unwrap()],
        &fixture("stdlib/main/ok.tess"),
    );
    assert_eq!(code, 0, "{output}");

    let (code, stdout, stderr) = output_of(
        tessc()
            .arg("run")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg(fixture("stdlib/main/ok.tess")),
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "stats 3\n");
}

#[test]
fn stdlib_subcommand_reports_roots_and_resolutions() {
    let root_a = fixture_abs("stdlib/root_a");

    let (code, stdout, stderr) = output_of(tessc().arg("stdlib").arg("--stdlib-dir").arg(&root_a));
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("stdlib roots (1):"), "{stdout}");
    assert!(stdout.contains("[--stdlib-dir]"), "{stdout}");

    let (code, stdout, stderr) = output_of(
        tessc()
            .arg("stdlib")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg("std::stats"),
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("->"), "{stdout}");
    assert!(stdout.contains("stats.tess"), "{stdout}");

    let (code, stdout, _) = output_of(
        tessc()
            .arg("stdlib")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg("std::fs"),
    );
    assert_eq!(code, 0);
    assert!(stdout.contains("builtin"), "{stdout}");

    let (code, stdout, _) = output_of(
        tessc()
            .arg("stdlib")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg("std::nope"),
    );
    assert_eq!(code, 1);
    assert!(stdout.contains("missing"), "{stdout}");
}

#[test]
fn multiple_roots_hit_the_same_module_is_e3009() {
    let root_a = fixture_abs("stdlib/root_a");
    let root_b = fixture_abs("stdlib/root_b");
    let (code, output) = check_with(
        &[
            "--stdlib-dir",
            root_a.to_str().unwrap(),
            "--stdlib-dir",
            root_b.to_str().unwrap(),
        ],
        &fixture("stdlib/main/ambiguous.tess"),
    );
    assert_eq!(code, 1, "{output}");
    assert!(has_human_code(&output, "E3009"), "{output}");
    assert!(output.contains("dup.tess"), "{output}");
}

#[test]
fn builtin_modules_always_win_over_files() {
    let root_a = fixture_abs("stdlib/root_a");
    let (code, stdout, stderr) = output_of(
        tessc()
            .arg("run")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg(fixture("stdlib/main/builtin.tess")),
    );
    assert_eq!(code, 0, "{stderr}");
    // The file root_a/fs.tess is ignored; std::fs is the builtin module.
    assert_eq!(stdout, "ok false\n");
}

#[test]
fn cli_roots_replace_the_environment() {
    let root_a = fixture_abs("stdlib/root_a");
    let root_b = fixture_abs("stdlib/root_b");

    let (code, stdout, _) = output_of(
        tessc()
            .env("TESS_STDLIB", &root_b)
            .arg("stdlib")
            .arg("std::stats"),
    );
    assert_eq!(code, 1, "{stdout}");
    assert!(stdout.contains("missing"), "{stdout}");

    let (code, stdout, _) = output_of(
        tessc()
            .env("TESS_STDLIB", &root_b)
            .arg("stdlib")
            .arg("--stdlib-dir")
            .arg(&root_a)
            .arg("std::stats"),
    );
    assert_eq!(code, 0, "{stdout}");
    assert!(stdout.contains("stats.tess"), "{stdout}");
}

#[test]
fn relative_stdlib_roots_are_cli_errors() {
    let (code, _, stderr) = output_of(
        tessc()
            .arg("check")
            .arg("--stdlib-dir")
            .arg("relative/root")
            .arg(fixture("stdlib/main/ok.tess")),
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("must be absolute"), "{stderr}");
}

#[test]
fn stdlib_diagnostics_use_logical_paths() {
    let root_a = fixture_abs("stdlib/root_a");
    let (code, output) = check_json_with_roots(&root_a, &fixture("stdlib/main/bad.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("\"file\":\"std/bad.tess\""), "{output}");
}

fn check_json_with_roots(root: &Path, path: &Path) -> (i32, String) {
    let (code, stdout, stderr) = output_of(
        tessc()
            .arg("check")
            .arg("--diagnostics=json")
            .arg("--stdlib-dir")
            .arg(root)
            .arg(path),
    );
    (code, format!("{stdout}{stderr}"))
}

#[test]
fn ir_is_identical_across_physical_roots() {
    let root_a = fixture_abs("stdlib/root_a");
    let copied = temp_dir("root-copy");
    copy_tree(&root_a, &copied);
    let main = fixture("stdlib/main/ok.tess");
    let first = ir_with(&main, &roots(&[&root_a]));
    let second = ir_with(&main, &roots(&[&copied]));
    assert_eq!(first, second);
    let _ = std::fs::remove_dir_all(&copied);
}
