//! M18 MIR lowering tests.
//!
//! These tests do not need LLVM or clang: they run the typed frontend and the
//! AST→MIR lowering directly through the library API.

use std::fs;
use std::path::Path;

use tessrc::lower::lower_program;
use tessrc::mir::MirProgram;

fn fixture_path(relative: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn fixture(relative: &str) -> String {
    let path = fixture_path(relative);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn lower(source: &str) -> MirProgram {
    let (outcome, table) = tessrc::check_source_typed(source);
    assert!(
        outcome.diagnostics.is_empty(),
        "frontend diagnostics: {:?}",
        outcome.diagnostics
    );
    let program = lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
        .expect("lowering succeeds");
    let errors = program.verify();
    assert!(errors.is_empty(), "MIR verify errors: {errors:?}");
    program
}

#[test]
fn hello_world_lowers_to_mir() {
    let program = lower(&fixture("run/ok/hello.tess"));
    let text = program.render();
    assert!(text.contains(".func tess_fn_main () -> unit {"));
    assert!(text.contains("call print("), "text:\n{text}");
    assert!(text.contains(".string .Lstr0 = \"Hello, Tess!\""));
}

#[test]
fn arithmetic_fixture_lowers_and_verifies() {
    let program = lower(&fixture("run/ok/arith.tess"));
    let text = program.render();
    assert!(text.contains(".func tess_fn_add (i64 v0, i64 v1) -> i64 {"));
    assert!(text.contains(".func tess_fn_fib (i64 v0) -> i64 {"));
    assert!(text.contains("add.checked i64"));
    assert!(text.contains("div.checked i64"));
    assert!(text.contains("rem.checked i64"));
    assert!(text.contains("cmp.lt i64"));
}

#[test]
fn mir_output_is_deterministic() {
    let program = lower(&fixture("run/ok/arith.tess"));
    let first = program.render();
    let second = program.render();
    assert_eq!(first, second);
    assert!(!first.contains(env!("CARGO_MANIFEST_DIR")));
}

#[test]
fn control_flow_lowers() {
    let program = lower(&fixture("run/ok/control.tess"));
    let text = program.render();
    assert!(text.contains("cond_br"));
    assert!(text.contains("br bb"));
}

#[test]
fn cli_emits_mir_without_linking() {
    let dir = std::env::temp_dir().join(format!("tess-mir-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let output = dir.join("hello");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(fixture_path("run/ok/hello.tess"))
        .status()
        .expect("run tessrc");
    assert!(status.success(), "tessrc exited with {status}");
    let mir = fs::read_to_string(output.with_extension("mir")).expect("read .mir");
    assert!(mir.starts_with(".mir mir-v1\n"));
    assert!(mir.contains("call print("));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn generic_function_is_monomorphised_on_call() {
    let (outcome, table) = tessrc::check_source_typed(
        "fn id<T>(value: T) -> T {\n    return value;\n}\n\nfn main() -> Unit {\n    let value: Int = id(7);\n    return;\n}\n",
    );
    assert!(outcome.diagnostics.is_empty());
    let program = lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
        .expect("generic free functions are monomorphised on call");
    assert!(
        program
            .functions
            .iter()
            .any(|function| function.symbol == "tess_fn_id__i64"),
        "expected the i64 specialization, got {:?}",
        program
            .functions
            .iter()
            .map(|function| function.symbol.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mir_text_roundtrips_through_parser() {
    for relative in [
        "run/ok/hello.tess",
        "run/ok/arith.tess",
        "run/ok/control.tess",
        "run/ok/bool.tess",
        "run/ok/cast.tess",
        "run/ok/string.tess",
        "run/ok/array_push_growth.tess",
        "run/ok/arc_nested.tess",
        "bench/structs_enums.tess",
        "m23c/arrays_methods.tess",
    ] {
        let program = lower(&fixture(relative));
        let text = program.render();
        let parsed = tessrc::mir::parse::parse_program(&text)
            .unwrap_or_else(|err| panic!("parse {relative}: {err}\n{text}"));
        let errors = parsed.verify();
        assert!(errors.is_empty(), "verify {relative}: {errors:?}");
        assert_eq!(parsed.render(), text, "roundtrip mismatch for {relative}");
    }
}

#[test]
fn mir_parser_reports_strict_errors() {
    assert!(tessrc::mir::parse::parse_program("").is_err());
    assert!(tessrc::mir::parse::parse_program(".mir mir-v2\n.target x\n").is_err());
    assert!(tessrc::mir::parse::parse_program(".mir mir-v1\n").is_err());
    let text = ".mir mir-v1\n.target x86_64-unknown-linux-gnu\n\n.func tess_fn_main () -> unit {\nbb0:\n  bogus\n  return\n}\n";
    assert!(tessrc::mir::parse::parse_program(text).is_err());
    let undefined = ".mir mir-v1\n.target x86_64-unknown-linux-gnu\n\n.func tess_fn_main () -> unit {\nbb0:\n  return v9\n}\n";
    let program = tessrc::mir::parse::parse_program(undefined).expect("parses structurally");
    assert!(!program.verify().is_empty());
}

#[test]
fn cli_builds_mir_input_and_rejects_invalid_with_exit_two() {
    let dir = std::env::temp_dir().join(format!("tess-mir-build-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let stem = dir.join("hello");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--emit-mir")
        .arg("--no-link")
        .arg("-o")
        .arg(&stem)
        .arg(fixture_path("run/ok/hello.tess"))
        .status()
        .expect("run tessrc --emit-mir");
    assert!(status.success());
    let mir = stem.with_extension("mir");
    let exe = if cfg!(windows) {
        dir.join("from_mir.exe")
    } else {
        dir.join("from_mir")
    };
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("-o")
        .arg(&exe)
        .arg(&mir)
        .output()
        .expect("build .mir");
    assert!(
        built.status.success(),
        "build .mir failed:\n{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    let run = std::process::Command::new(&exe).output().expect("run built exe");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, Tess!");

    // Bad schema and a verify failure must exit with status 2 and write nothing.
    let bad = dir.join("bad.mir");
    fs::write(&bad, ".mir mir-v9\n.target x86_64-unknown-linux-gnu\n").unwrap();
    let output = dir.join("bad_out");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&bad)
        .output()
        .expect("build bad .mir");
    assert_eq!(result.status.code(), Some(2));
    assert!(!output.exists());

    let undefined = dir.join("undefined.mir");
    fs::write(
        &undefined,
        format!(
            ".mir mir-v1\n.target {}\n\n.func tess_fn_main () -> unit {{\nbb0:\n  return v9\n}}\n",
            tessrc::plugin::target_triple()
        ),
    )
    .unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&undefined)
        .output()
        .expect("build undefined .mir");
    assert_eq!(result.status.code(), Some(2));
    assert!(!output.exists());
    let _ = fs::remove_dir_all(&dir);
}
