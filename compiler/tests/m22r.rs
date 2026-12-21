//! v0.5 M22R: Windows x64 plugin runtime and MIR plugin bridges.
//!
//! Windows-only: these tests build the `tessrt.lib` COFF archive with
//! `tessrc build-runtime --target x86_64-pc-windows-msvc` (which now includes
//! `plugin.obj` and the kernel32-backed `plugin_os.obj`), compile the M12
//! dynamic/static plugin fixtures through the MIR bridge + self-hosted
//! assembler + PE linker, and run the resulting hosts. `PATH` is poisoned and
//! `TESS_AS`/`TESS_CC` point at missing files so any fallback to GNU `as` or a
//! C compiler fails loudly.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::archive::read_coff_archive;

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn repo_runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22r-{label}-{}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn temp_project(label: &str) -> PathBuf {
    let dir = temp_dir(label);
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

/// An empty directory used as `PATH`; no external tool can be found there.
fn empty_path(dir: &Path) -> PathBuf {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    path
}

fn self_hosted_command(dir: &Path) -> Command {
    let path = empty_path(dir);
    let mut command = tessrc();
    command
        .env("PATH", &path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", repo_runtime());
    command
}

fn build(dir: &Path, source: &str) -> Output {
    self_hosted_command(dir)
        .args(["build", "--manifest", "tess.toml", source])
        .current_dir(dir)
        .output()
        .expect("run tessrc build")
}

fn run_exe(path: &Path, dir: &Path) -> Output {
    Command::new(path)
        .current_dir(dir)
        .output()
        .expect("run exe")
}

fn exe(dir: &Path, stem: &str) -> PathBuf {
    dir.join("host").join("src").join(stem)
}

fn plugin_dll(dir: &Path) -> PathBuf {
    dir.join("dist")
        .join("math")
        .join("x86_64-pc-windows-msvc")
        .join("math.dll")
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn set_mode(dir: &Path, mode: &str) {
    let manifest = fs::read_to_string(dir.join("tess.toml")).expect("manifest");
    fs::write(
        dir.join("tess.toml"),
        manifest.replace(
            "plugin-mode = \"dynamic\"",
            &format!("plugin-mode = \"{mode}\""),
        ),
    )
    .expect("write manifest");
}

/// The Windows runtime archive carries both plugin members and is
/// deterministic across two builds.
#[test]
fn runtime_archive_includes_plugin_members() {
    let dir = temp_dir("runtime");
    let first = dir.join("first.lib");
    let second = dir.join("second.lib");
    for output in [&first, &second] {
        let result = tessrc()
            .args([
                "build-runtime",
                "--target",
                "x86_64-pc-windows-msvc",
                "-o",
                output.to_str().unwrap(),
            ])
            .output()
            .expect("run tessrc build-runtime");
        assert!(
            result.status.success(),
            "build-runtime failed: {}",
            stderr(&result)
        );
    }
    let a = fs::read(&first).expect("read first archive");
    let b = fs::read(&second).expect("read second archive");
    assert_eq!(a, b, "runtime archives must be byte-identical");

    let members = read_coff_archive(&a).expect("parse COFF archive");
    let names: Vec<String> = members.iter().map(|member| member.name.clone()).collect();
    for expected in ["plugin.obj", "plugin_os.obj"] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected}: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dynamic_plugin_runs_without_external_tools() {
    let dir = temp_project("dynamic");
    let output = build(&dir, "host/src/main.tess");
    assert!(
        output.status.success(),
        "dynamic build failed: {}",
        stderr(&output)
    );
    assert!(plugin_dll(&dir).is_file(), "plugin DLL missing");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n", "stderr: {}", stderr(&run));
    assert_eq!(run.status.code(), Some(0));

    // The generated DLL satisfies the same static ABI contract check as the
    // Linux shared object.
    let verify = self_hosted_command(&dir)
        .args([
            "abi",
            "verify",
            "dist/math/math.tessabi.json",
            "--library",
            plugin_dll(&dir).to_str().unwrap(),
        ])
        .current_dir(&dir)
        .output()
        .expect("run abi verify");
    assert!(
        verify.status.success(),
        "abi verify failed: stdout={} stderr={}",
        text(&verify),
        stderr(&verify)
    );
}

#[test]
fn static_plugin_runs_without_external_tools() {
    let dir = temp_project("static");
    set_mode(&dir, "static");
    let output = build(&dir, "host/src/main.tess");
    assert!(
        output.status.success(),
        "static build failed: {}",
        stderr(&output)
    );
    assert!(!dir.join("dist").exists(), "static must not produce dist/");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n", "stderr: {}", stderr(&run));
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn owned_string_results_are_copied() {
    for mode in ["dynamic", "static"] {
        let dir = temp_project(&format!("string-{mode}"));
        set_mode(&dir, mode);
        fs::write(
            dir.join("host/src/version.tess"),
            concat!(
                "import plugin::math;\n\n",
                "fn main() -> Result<Unit, Error> {\n",
                "    let version = math::version()?;\n",
                "    print(format(\"v={}\\n\", version));\n",
                "    return ok(());\n",
                "}\n",
            ),
        )
        .expect("write version host");
        let output = build(&dir, "host/src/version.tess");
        assert!(
            output.status.success(),
            "{mode} string build failed: {}",
            stderr(&output)
        );
        let run = run_exe(&exe(&dir, "version"), &dir);
        assert_eq!(text(&run), "v=0.3.0\n", "mode {mode}");
        assert_eq!(run.status.code(), Some(0));
    }
}

#[test]
fn plugin_panic_is_reported_in_both_modes() {
    for mode in ["dynamic", "static"] {
        let dir = temp_project(&format!("panic-{mode}"));
        set_mode(&dir, mode);
        let output = build(&dir, "host/src/panic.tess");
        assert!(
            output.status.success(),
            "{mode} panic build failed: {}",
            stderr(&output)
        );
        let run = run_exe(&exe(&dir, "panic"), &dir);
        assert_eq!(text(&run), "caught code=1104\n", "mode {mode}");
    }
}

#[test]
fn plugin_error_codes_round_trip() {
    // R1101: the declared library path is missing.
    let missing = temp_project("r1101");
    let manifest = fs::read_to_string(missing.join("tess.toml"))
        .expect("manifest")
        .replace(
            "source = \"math/src/math.tess\"",
            "path = \"missing/math.dll\"",
        );
    fs::write(missing.join("tess.toml"), manifest).expect("write manifest");
    let output = build(&missing, "host/src/catch.tess");
    assert!(
        output.status.success(),
        "R1101 build failed: {}",
        stderr(&output)
    );
    assert_eq!(
        text(&run_exe(&exe(&missing, "catch"), &missing)),
        "code=1101\n"
    );

    // R1103: build a real DLL, then declare a different ABI version.
    let version = temp_project("r1103");
    let output = build(&version, "host/src/main.tess");
    assert!(
        output.status.success(),
        "R1103 build failed: {}",
        stderr(&output)
    );
    let generated = fs::read_to_string(version.join("dist/math/math.tessabi.json"))
        .expect("generated contract");
    assert!(
        generated.contains("\"abiVersion\": 1"),
        "unexpected generated contract"
    );
    fs::write(
        version.join("math.tessabi.json"),
        generated.replace("\"abiVersion\": 1", "\"abiVersion\": 2"),
    )
    .expect("write bumped contract");
    fs::write(
        version.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n\
         [plugins.math]\nabi = \"math.tessabi.json\"\n\
         path = \"dist/math/x86_64-pc-windows-msvc/math.dll\"\n",
    )
    .expect("write manifest");
    let output = build(&version, "host/src/catch.tess");
    assert!(
        output.status.success(),
        "R1103 host build failed: {}",
        stderr(&output)
    );
    assert_eq!(
        text(&run_exe(&exe(&version, "catch"), &version)),
        "code=1103\n"
    );

    // R1105: SHA-256 mismatch against an otherwise valid library.
    let digest = temp_project("r1105");
    let output = build(&digest, "host/src/main.tess");
    assert!(
        output.status.success(),
        "R1105 build failed: {}",
        stderr(&output)
    );
    fs::write(
        digest.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n\
         [plugins.math]\nabi = \"math.tessabi.json\"\n\
         path = \"dist/math/x86_64-pc-windows-msvc/math.dll\"\n\
         sha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n",
    )
    .expect("write manifest");
    let output = build(&digest, "host/src/catch.tess");
    assert!(
        output.status.success(),
        "R1105 host build failed: {}",
        stderr(&output)
    );
    assert_eq!(
        text(&run_exe(&exe(&digest, "catch"), &digest)),
        "code=1105\n"
    );
}
