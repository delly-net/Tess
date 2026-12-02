//! v0.4 M15: graph-aware code generation and toolchain behaviour.

mod common;

use std::fs;

use common::*;
use tessc::check;
use tessc::codegen::{generate_llvm_typed_with, CodegenOptions};
use tessc::module;

fn llvm_for(path: &std::path::Path, roots: &module::StdlibRoots) -> String {
    let loaded = module::load_graph(path, roots).expect("load graph");
    assert!(
        loaded.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        loaded.diagnostics
    );
    let (diagnostics, table) = check::check_program_typed(&loaded.graph.lowered);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let options = CodegenOptions {
        source_file: path.to_string_lossy().to_string(),
        module_ids: loaded.graph.module_ids.clone(),
        ..CodegenOptions::default()
    };
    generate_llvm_typed_with(&loaded.graph.lowered, "program", &table, &options)
        .expect("generate IR")
}

#[test]
fn run_outputs_cross_module_functions() {
    let (code, stdout) = run(&fixture("run/basic/main.tess"));
    assert_eq!(code, 0);
    assert_eq!(stdout, "hello, Tess\n");

    let (code, stdout) = run(&fixture("run/types/main.tess"));
    assert_eq!(code, 0);
    // Default field value is evaluated in the defining module; BASE=40.
    assert_eq!(stdout, "mod 3 80\n");
}

#[test]
fn diamond_dependencies_load_once() {
    let (code, stdout) = run(&fixture("ok/diamond/main.tess"));
    assert_eq!(code, 0);
    assert_eq!(stdout, "6 7\n");
}

#[test]
fn same_named_functions_do_not_collide() {
    let (code, stdout) = run(&fixture("ok/samename/main.tess"));
    assert_eq!(code, 0);
    assert_eq!(stdout, "1 2\n");

    let ir = llvm_for(
        &fixture("ok/samename/main.tess"),
        &module::StdlibRoots::default(),
    );
    assert!(ir.contains("tess_fn_value"), "{ir}");
    assert!(ir.contains("tess_m1_fn_value"), "{ir}");
}

#[test]
fn imported_tests_are_not_run() {
    let (code, stdout, stderr) = output_of(tessc().arg("test").arg(fixture("ok/tests/main.tess")));
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("TAP version 13"), "{stdout}");
    assert!(stdout.contains("1..1"), "{stdout}");
    assert!(stdout.contains("root test runs"), "{stdout}");
    assert!(!stdout.contains("imported test"), "{stdout}");
}

#[test]
fn doc_renders_file_imports() {
    let (code, stdout, stderr) = output_of(tessc().arg("doc").arg(fixture("doc/modules.tess")));
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("## Imports"), "{stdout}");
    assert!(stdout.contains("import \"util.tess\" as util"), "{stdout}");
    assert!(stdout.contains("import std::fs"), "{stdout}");
}

#[test]
fn repeated_generation_is_byte_identical() {
    let path = fixture("ok/types/main.tess");
    let first = llvm_for(&path, &module::StdlibRoots::default());
    let second = llvm_for(&path, &module::StdlibRoots::default());
    assert_eq!(first, second);
}

#[test]
fn build_writes_a_deterministic_ir_file() {
    let dir = temp_dir("build");
    let output = dir.join("program");
    let (code, _, stderr) = output_of(
        tessc()
            .arg("build")
            .arg("--llvm-only")
            .arg("-o")
            .arg(&output)
            .arg(fixture("ok/basic/main.tess")),
    );
    assert_eq!(code, 0, "{stderr}");
    let ll = output.with_extension("ll");
    if ll.is_file() {
        let first = fs::read(&ll).expect("read IR");
        let (code, _, stderr) = output_of(
            tessc()
                .arg("build")
                .arg("--llvm-only")
                .arg("-o")
                .arg(&output)
                .arg(fixture("ok/basic/main.tess")),
        );
        assert_eq!(code, 0, "{stderr}");
        let second = fs::read(&ll).expect("read IR");
        assert_eq!(first, second);
    }
    let _ = fs::remove_dir_all(&dir);
}
