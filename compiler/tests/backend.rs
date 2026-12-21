//! v0.5 M19 end-to-end tests for the self-hosted x86-64 assembly backend.
//!
//! These tests require a GNU `as` and a system C compiler (`cc`) but no LLVM.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn run_fixture(relative: &str) -> (i32, String, String) {
    let output = tessrc()
        .arg("run")
        .arg(fixture(relative))
        .output()
        .expect("run tessrc");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-backend-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn core_fixtures_build_and_run() {
    let cases = [
        ("run/ok/hello.tess", "Hello, Tess!"),
        ("run/ok/arith.tess", "x=14\nfib=55\nq=3 r=2\n"),
        ("run/ok/control.tess", "sum=12\nbig\n"),
        ("run/ok/string.tess", "Hello, Tess!\nlen=4\nupper=TESS\n"),
        (
            "run/ok/cast.tess",
            "y=200\nz=200\nk=-5\ns=255\nmin=-9223372036854775808\n",
        ),
        ("run/ok/array_push_growth.tess", "100 198\n10 n9\n"),
    ];
    for (fixture_name, expected) in cases {
        let (code, stdout, stderr) = run_fixture(fixture_name);
        assert_eq!(code, 0, "{fixture_name}: {stderr}");
        assert_eq!(stdout, expected, "{fixture_name}");
    }
}

#[test]
fn structs_enums_and_match_run() {
    let dir = temp_dir("aggregates");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        r#"struct Point {
    x: Int,
    y: Int,
}

enum Shape {
    Dot,
    Line(Int),
}

fn classify(shape: Shape) -> Int {
    match (shape) {
        case Dot => {
            return 1;
        }
        case Line(n) => {
            return n;
        }
    }
}

fn main() -> Unit {
    let p = Point { x: 3, y: 4 };
    let total = p.x + p.y + classify(Shape::Dot) + classify(Shape::Line(7));
    print(format("{}\n", total));
    return;
}
"#,
    )
    .expect("write source");
    let output = tessrc().arg("run").arg(&source).output().expect("run tessrc");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "15");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn emit_asm_is_deterministic() {
    let dir = temp_dir("asm");
    let output = dir.join("program");
    let first = tessrc()
        .arg("build")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&output)
        .arg(fixture("run/ok/arith.tess"))
        .output()
        .expect("build");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let asm_path = output.with_extension("s");
    let first_text = fs::read_to_string(&asm_path).expect("first asm");

    let second = tessrc()
        .arg("build")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&output)
        .arg(fixture("run/ok/arith.tess"))
        .output()
        .expect("build");
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_text = fs::read_to_string(&asm_path).expect("second asm");
    assert_eq!(first_text, second_text);
    assert!(first_text.contains("\t.text"));
    assert!(!first_text.contains("LLVM"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsupported_features_are_explicit_errors() {
    let dir = temp_dir("unsupported");
    let source = dir.join("main.tess");
    // v0.5 M23C supports generic functions; capturing lambdas still fail with
    // E4008 (non-capturing lambdas are supported).
    fs::write(
        &source,
        "fn main() -> Unit {\n    let x = 1;\n    let f = fn(y: Int) -> Int { return x + y; };\n    print(format(\"{}\\n\", f(1).to_string()));\n    return;\n}\n",
    )
    .expect("write source");
    let output = tessrc().arg("build").arg(&source).output().expect("build");
    assert_eq!(output.status.code(), Some(1));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("E4008"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}
