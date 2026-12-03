//! M12A integration tests: dynamic plugin manifests, synthetic call surface,
//! lazy loading, R11xx errors and the "check never loads" invariant.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn temp_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m12a-{label}-{}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(&fixture(), &dir);
    dir
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target");
    for entry in fs::read_dir(source).expect("read dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy file");
        }
    }
}

fn tessc(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tessc"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run tessc")
}

fn run_exe(path: &Path, dir: &Path) -> Output {
    Command::new(path)
        .current_dir(dir)
        .output()
        .expect("run exe")
}

fn exe(dir: &Path, stem: &str) -> PathBuf {
    dir.join("host")
        .join("src")
        .join(format!("{stem}{}", std::env::consts::EXE_SUFFIX))
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn no_clang() -> bool {
    tessc::codegen::find_clang().is_none()
}

#[test]
fn dynamic_plugin_calls_and_auto_builds() {
    if no_clang() {
        return;
    }
    let dir = temp_project("calls");
    let output = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        output.status.success(),
        "build failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        dir.join("dist")
            .join("math")
            .join(if cfg!(windows) {
                "x86_64-pc-windows-msvc"
            } else if cfg!(target_os = "macos") {
                "aarch64-apple-darwin"
            } else {
                "x86_64-unknown-linux-gnu"
            })
            .exists(),
        "auto-built plugin directory"
    );
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n");
}

#[test]
fn check_does_not_load_plugin() {
    if no_clang() {
        return;
    }
    let dir = temp_project("check");
    let mut manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
    manifest.push_str("path = \"missing/math.dll\"\n");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let output = tessc(
        &dir,
        &["check", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        output.status.success(),
        "check should not load plugins: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn missing_library_reports_r1101() {
    if no_clang() {
        return;
    }
    let dir = temp_project("r1101");
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace(
            "source = \"math/src/math.tess\"",
            "path = \"missing/math.dll\"",
        );
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1101\n");
}

#[test]
fn abi_version_mismatch_reports_r1103() {
    if no_clang() {
        return;
    }
    let dir = temp_project("r1103");
    let contract_path = dir.join("math.tessabi.json");
    let mut contract = fs::read_to_string(&contract_path).expect("contract");
    contract = contract.replace("\"abiVersion\": 1", "\"abiVersion\": 2");
    fs::write(&contract_path, contract).expect("write contract");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1103\n");
}

fn contract_hash(text: &str) -> String {
    let key = "\"hash\"";
    let after_key = &text[text.find(key).expect("hash key") + key.len()..];
    let after_colon = &after_key[after_key.find(':').expect("hash colon") + 1..];
    let after_quote = &after_colon[after_colon.find('"').expect("hash quote") + 1..];
    let end = after_quote.find('"').expect("hash end");
    after_quote[..end].to_string()
}

#[test]
fn missing_symbol_reports_r1102() {
    if no_clang() {
        return;
    }
    let dir = temp_project("r1102");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "plugin build failed: {}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let (target, ext) = if cfg!(windows) {
        ("x86_64-pc-windows-msvc", "dll")
    } else if cfg!(target_os = "macos") {
        ("aarch64-apple-darwin", "dylib")
    } else {
        ("x86_64-unknown-linux-gnu", "so")
    };
    let library = dir
        .join("dist")
        .join("math")
        .join(target)
        .join(format!("math.{ext}"));
    assert!(library.is_file(), "missing plugin library: {library:?}");
    let contract = fs::read_to_string(dir.join("math.tessabi.json")).expect("contract");
    let hash = contract_hash(&contract);

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let probe = manifest_dir.join("tests").join("plugin_symbol_probe.c");
    let probe_exe = dir.join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    let compile = Command::new(tessc::codegen::find_clang().expect("clang"))
        .arg("-I")
        .arg(manifest_dir.join("src"))
        .arg("-o")
        .arg(&probe_exe)
        .arg(&probe)
        .output()
        .expect("compile probe");
    assert!(
        compile.status.success(),
        "probe compile failed:\n{}{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&probe_exe)
        .arg(&library)
        .arg(&hash)
        .output()
        .expect("run probe");
    assert_eq!(
        text(&run).trim(),
        "R1102",
        "probe failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn plugin_panic_reports_r1104() {
    if no_clang() {
        return;
    }
    let dir = temp_project("r1104");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/panic.tess"],
    );
    assert!(build.status.success(), "build failed");
    let run = run_exe(&exe(&dir, "panic"), &dir);
    assert_eq!(text(&run), "caught code=1104\n");
}

#[test]
fn dynamic_requires_path_or_source_e9008() {
    let dir = temp_project("e9008");
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace("source = \"math/src/math.tess\"\n", "");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let output = tessc(
        &dir,
        &["check", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("E9008"), "expected E9008: {combined}");
}

#[test]
fn dynlib_inspection_api() {
    if no_clang() {
        return;
    }
    let dir = temp_project("dynlib");
    let target = if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let source = format!(
        "import std::dynlib;\n\nfn main() -> Result<Unit, Error> {{\n    var module = dynlib::open(\"dist/math/{target}/math.{ext}\")?;\n    let version = dynlib::abi_version(&module)?;\n    print(format(\"{{}}\\n\", version));\n    let has = dynlib::has_symbol(&module, \"tess_math_add\")?;\n    if (has) {{\n        print(\"has\\n\");\n    }}\n    dynlib::close(&var module);\n    return ok(());\n}}\n"
    );
    fs::write(dir.join("host/src/dynlib.tess"), source).expect("write dynlib source");
    let main_build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(main_build.status.success(), "plugin build failed");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/dynlib.tess"],
    );
    assert!(
        build.status.success(),
        "dynlib build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = run_exe(&exe(&dir, "dynlib"), &dir);
    assert_eq!(text(&run), "1\nhas\n");
}

#[test]
fn sha256_mismatch_reports_r1105() {
    if no_clang() {
        return;
    }
    let dir = temp_project("r1105");
    let built = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(built.status.success(), "plugin build failed");
    let target = if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let manifest = format!(
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n[plugins.math]\nabi = \"math.tessabi.json\"\npath = \"dist/math/{target}/math.{ext}\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n"
    );
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let build = tessc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "host build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1105\n");
}
