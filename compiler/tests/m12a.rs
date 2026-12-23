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

fn tessrc(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run tessrc")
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

/// v0.5 M24: the self-hosted MIR backend supports x86-64 Linux and Windows.
fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

#[test]
fn dynamic_plugin_calls_and_auto_builds() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("calls");
    let output = tessrc(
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
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("check");
    // Build once so the `.tlb` archive and shared library exist.
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "plugin build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace("source = \"math/src/math.tess\"", "tlb = \"dist/math/math.tlb\"");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let target = if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let _ = fs::remove_dir_all(dir.join("dist").join("math").join(target));
    let output = tessrc(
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
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("r1101");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "build failed");
    let target = if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let _ = fs::remove_dir_all(dir.join("dist").join("math").join(target));
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1101\n");
}

#[test]
fn abi_version_mismatch_reports_r1103() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("r1103");
    // Build once so the plugin library and its contract exist.
    let built = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        built.status.success(),
        "plugin build failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let generated = fs::read_to_string(dir.join("dist/math/math.tessabi.json"))
        .expect("generated contract");
    assert!(
        generated.contains("\"abiVersion\": 1"),
        "unexpected generated contract"
    );
    fs::write(
        dir.join("math.tessabi.json"),
        generated.replace("\"abiVersion\": 1", "\"abiVersion\": 2"),
    )
    .expect("write bumped contract");
    // Reference the archive and keep the explicit `abi` contract so the host
    // bridge expects abiVersion=2 while the archive-built library reports 1.
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace("source = \"math/src/math.tess\"", "tlb = \"dist/math/math.tlb\"");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(
        text(&run),
        "code=1103\n",
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

// v0.5 M24: the R1102 white-box C probe included `runtime.c` directly and
// was removed together with the C toolchain path. R1102 stays covered by
// `runtime/core/plugin.tess` and the R1101/R1103/R1105 bridge regressions.

#[test]
fn plugin_panic_reports_r1104() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("r1104");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/panic.tess"],
    );
    assert!(build.status.success(), "build failed");
    let run = run_exe(&exe(&dir, "panic"), &dir);
    assert_eq!(text(&run), "caught code=1104\n");
}

#[test]
fn dynamic_requires_source_or_tlb_e9008() {
    let dir = temp_project("e9008");
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace("source = \"math/src/math.tess\"\n", "");
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let output = tessrc(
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
    if !native_backend_available() {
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
    let main_build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(main_build.status.success(), "plugin build failed");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/dynlib.tess"],
    );
    assert!(
        build.status.success(),
        "dynlib build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = run_exe(&exe(&dir, "dynlib"), &dir);
    assert_eq!(
        text(&run),
        "1\nhas\n",
        "status: {:?}, stderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn sha256_mismatch_reports_r1105() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("r1105");
    let built = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(built.status.success(), "plugin build failed");
    let manifest = "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n[plugins.math]\ntlb = \"dist/math/math.tlb\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n";
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(build.status.success(), "host build failed");
    let run = run_exe(&exe(&dir, "catch"), &dir);
    assert_eq!(text(&run), "code=1105\n");
}
