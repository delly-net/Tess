//! M22H integration tests: self-hosted plugin bridge code generation.
//!
//! Dynamic and static plugin hosts are built through MIR + the self-hosted
//! assembler and `tess-link` with `PATH`, `TESS_AS` and `TESS_CC` poisoned, so
//! any fallback to GNU `as`, a system C compiler or the removed generated C
//! bridge fails loudly. The fixtures come from the M12A/M12B suites.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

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

fn temp_project(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22h-{label}-{}-{stamp}", std::process::id()));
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

fn empty_path(dir: &Path) -> PathBuf {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    path
}

/// `tessrc` with every external toolchain lookup poisoned.
fn tessrc(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(args)
        .current_dir(dir)
        .env("PATH", empty_path(dir))
        .env("TESS_AS", dir.join("missing-as"))
        .env("TESS_CC", dir.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", repo_runtime())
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
    dir.join("host").join("src").join(stem)
}

fn so_path(dir: &Path) -> PathBuf {
    dir.join("dist")
        .join("math")
        .join("x86_64-unknown-linux-gnu")
        .join("math.so")
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn set_mode(dir: &Path, mode: &str) {
    let manifest = fs::read_to_string(dir.join("tess.toml"))
        .expect("manifest")
        .replace(
            "plugin-mode = \"dynamic\"",
            &format!("plugin-mode = \"{mode}\""),
        );
    fs::write(dir.join("tess.toml"), manifest).expect("write manifest");
}

#[test]
fn dynamic_plugin_runs_without_external_tools() {
    let dir = temp_project("dynamic");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "dynamic build failed: {}",
        stderr(&build)
    );
    assert!(so_path(&dir).is_file(), "plugin shared object missing");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn static_plugin_runs_without_external_tools() {
    let dir = temp_project("static");
    set_mode(&dir, "static");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "static build failed: {}",
        stderr(&build)
    );
    assert!(!dir.join("dist").exists(), "static must not produce dist/");
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert_eq!(text(&run), "3\nHello, 4!\n7\n");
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
        let build = tessrc(
            &dir,
            &["build", "--manifest", "tess.toml", "host/src/version.tess"],
        );
        assert!(
            build.status.success(),
            "{mode} string build failed: {}",
            stderr(&build)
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
        let build = tessrc(
            &dir,
            &["build", "--manifest", "tess.toml", "host/src/panic.tess"],
        );
        assert!(
            build.status.success(),
            "{mode} panic build failed: {}",
            stderr(&build)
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
    let build = tessrc(
        &missing,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(
        build.status.success(),
        "R1101 build failed: {}",
        stderr(&build)
    );
    assert_eq!(
        text(&run_exe(&exe(&missing, "catch"), &missing)),
        "code=1101\n"
    );

    // R1103: build a real library, then declare a different ABI version while
    // keeping the generated hash so the version check is the failing one.
    let version = temp_project("r1103");
    let build = tessrc(
        &version,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "R1103 build failed: {}",
        stderr(&build)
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
         path = \"dist/math/x86_64-unknown-linux-gnu/math.so\"\n",
    )
    .expect("write manifest");
    let build = tessrc(
        &version,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(
        build.status.success(),
        "R1103 host build failed: {}",
        stderr(&build)
    );
    assert_eq!(
        text(&run_exe(&exe(&version, "catch"), &version)),
        "code=1103\n"
    );

    // R1105: SHA-256 mismatch against an otherwise valid library.
    let digest = temp_project("r1105");
    let build = tessrc(
        &digest,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "R1105 build failed: {}",
        stderr(&build)
    );
    fs::write(
        digest.join("tess.toml"),
        "[package]\nname = \"host\"\nversion = \"0.3.0\"\n\n[build]\nplugin-mode = \"dynamic\"\n\n\
         [plugins.math]\nabi = \"math.tessabi.json\"\n\
         path = \"dist/math/x86_64-unknown-linux-gnu/math.so\"\n\
         sha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n",
    )
    .expect("write manifest");
    let build = tessrc(
        &digest,
        &["build", "--manifest", "tess.toml", "host/src/catch.tess"],
    );
    assert!(
        build.status.success(),
        "R1105 host build failed: {}",
        stderr(&build)
    );
    assert_eq!(
        text(&run_exe(&exe(&digest, "catch"), &digest)),
        "code=1105\n"
    );
}

#[test]
fn try_propagation_and_result_main() {
    let dir = std::env::temp_dir().join(format!(
        "tess-m22h-try-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        concat!(
            "fn read(value: Int) -> Result<Int, Error> {\n",
            "    if (value < 0) {\n",
            "        return err(Error::new(\"negative\"));\n",
            "    }\n",
            "    return ok(value);\n",
            "}\n\n",
            "fn main() -> Result<Unit, Error> {\n",
            "    let value = read(21)?;\n",
            "    print(format(\"value={}\\n\", value));\n",
            "    return ok(());\n",
            "}\n",
        ),
    )
    .expect("write source");
    let executable = dir.join("app");
    let build = tessrc(
        &dir,
        &[
            "build",
            "-o",
            executable.to_str().unwrap(),
            source.to_str().unwrap(),
        ],
    );
    assert!(
        build.status.success(),
        "try build failed: {}",
        stderr(&build)
    );
    let run = run_exe(&executable, &dir);
    assert_eq!(text(&run), "value=21\n");
    assert_eq!(run.status.code(), Some(0));

    fs::write(
        &source,
        concat!(
            "fn main() -> Result<Unit, Error> {\n",
            "    return err(Error::new(\"boom\"));\n",
            "}\n",
        ),
    )
    .expect("write failing source");
    let build = tessrc(
        &dir,
        &[
            "build",
            "-o",
            executable.to_str().unwrap(),
            source.to_str().unwrap(),
        ],
    );
    assert!(
        build.status.success(),
        "error main build failed: {}",
        stderr(&build)
    );
    let run = run_exe(&executable, &dir);
    assert_eq!(run.status.code(), Some(1));
    assert_eq!(stderr(&run), "error: boom\n");
}

#[test]
fn option_try_propagation() {
    let dir = std::env::temp_dir().join(format!(
        "tess-m22h-option-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        concat!(
            "fn find(value: Int) -> Int? {\n",
            "    if (value > 0) {\n",
            "        return some(value);\n",
            "    }\n",
            "    return none;\n",
            "}\n\n",
            "fn bump(value: Int) -> Int? {\n",
            "    let found = find(value)?;\n",
            "    return some(found + 1);\n",
            "}\n\n",
            "fn main() -> Unit {\n",
            "    match (bump(3)) {\n",
            "        case some(v) => { print(format(\"some {}\\n\", v)); }\n",
            "        case none => { print(\"none\\n\"); }\n",
            "    }\n",
            "    match (bump(-1)) {\n",
            "        case some(v) => { print(format(\"some {}\\n\", v)); }\n",
            "        case none => { print(\"none\\n\"); }\n",
            "    }\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");
    let executable = dir.join("app");
    let build = tessrc(
        &dir,
        &[
            "build",
            "-o",
            executable.to_str().unwrap(),
            source.to_str().unwrap(),
        ],
    );
    assert!(
        build.status.success(),
        "option build failed: {}",
        stderr(&build)
    );
    let run = run_exe(&executable, &dir);
    assert_eq!(text(&run), "some 4\nnone\n");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn plugin_builds_are_reproducible() {
    let dir = temp_project("repeat");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "first build failed: {}",
        stderr(&build)
    );
    let host_first = fs::read(exe(&dir, "main")).expect("host bytes");
    let so_first = fs::read(so_path(&dir)).expect("so bytes");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "second build failed: {}",
        stderr(&build)
    );
    assert_eq!(fs::read(exe(&dir, "main")).expect("host bytes"), host_first);
    assert_eq!(fs::read(so_path(&dir)).expect("so bytes"), so_first);
}
