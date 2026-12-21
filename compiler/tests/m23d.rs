//! M23D integration tests: bootstrap stage2/stage3 fixed point and the
//! full run-corpus baseline.
//!
//! The first M23D slice turns the already-reachable self-build into a
//! repeatable acceptance criterion:
//!
//! * `tessrc` builds `compiler-tess` (stage1).
//! * stage1 builds the same module graph (stage2) and the two binaries must be
//!   byte-identical.
//! * stage2 builds the module graph again (stage3); stage2 and stage3 must be
//!   byte-identical (fixed point).
//!
//! The slice also records which fixtures under `compiler/tests/fixtures/run/`
//! the bootstrap compiler can build today. The baseline test lists known gaps
//! explicitly so a later slice that fixes one must update the list instead of
//! silently changing coverage; since the twenty-seventh M23C slice
//! (monomorphisation) the list is empty.
//!
//! The second M23D slice adds `bootstrap_cdylib_matches_reference_and_verifies`:
//! the bootstrap `build --lib` path must produce `.s` and `.so` files that are
//! byte-identical to the reference compiler for the `math`, `point` and
//! `flags` fixtures, pass `abi verify`, and fail closed (`E4020`) for
//! `--debug`/`--link-arg`.
//!
//! These tests are memory-heavy (about 2.8 GiB per self-build) and are meant to
//! run with `--test-threads=1`. The `SERIAL` lock keeps the two tests from
//! building stages concurrently even under the default test-thread count.

#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "support/memguard.rs"]
mod memguard;

/// Hard cap for every compiler child: usable memory after the 20% system
/// reserve. Falls back to 1 GiB when the OS refuses to report memory.
fn memory_cap_mb() -> u64 {
    memguard::memory_budget_mb().unwrap_or(1024)
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-m23d-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn runtime_archive() -> PathBuf {
    repo_root()
        .join("runtime")
        .join("prebuilt")
        .join("x86_64-unknown-linux-gnu")
        .join("libtessrt.a")
}

fn entry_point() -> PathBuf {
    repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess")
}

/// Build stage1 (`compiler-tess`) with the Rust reference compiler.
fn build_stage1() -> PathBuf {
    let dir = temp_dir("stage1");
    let output = dir.join("tessc");
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(entry_point())
        .env("PATH", "");
    let result = memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run tessrc build");
    assert!(
        result.status.success(),
        "stage1 build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    // The self-hosted link path consumes the prebuilt runtime archive; refresh
    // it so stage2/stage3 link against the same runtime as stage1.
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command.arg("build-runtime");
    let result = memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run tessrc build-runtime");
    assert!(
        result.status.success(),
        "runtime build failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    output
}

/// Build one compiler stage with another stage, using only the self-developed
/// object writer plus `tess-link` (empty `PATH`, absolute tool paths).
fn build_with(compiler: &Path, source: &Path, output: &Path) -> Output {
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("-o")
        .arg(output)
        .arg(source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    memguard::output_limited(&mut command, memory_cap_mb()).expect("run bootstrap build")
}

fn read(path: &Path, what: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("read {what} ({}): {error}", path.display()))
}

struct StagePaths {
    stage1: PathBuf,
    stage2: PathBuf,
    stage3: PathBuf,
}

fn stage_paths() -> &'static StagePaths {
    static PATHS: OnceLock<StagePaths> = OnceLock::new();
    PATHS.get_or_init(|| {
        let dir = temp_dir("stages");
        let stage1 = build_stage1();

        let stage2 = dir.join("tess-stage2");
        let result = build_with(&stage1, &entry_point(), &stage2);
        assert!(
            result.status.success(),
            "stage1 failed to build stage2:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            read(&stage1, "stage1"),
            read(&stage2, "stage2"),
            "stage1 and stage2 are not byte-identical"
        );

        let stage3 = dir.join("tess-stage3");
        let result = build_with(&stage2, &entry_point(), &stage3);
        assert!(
            result.status.success(),
            "stage2 failed to build stage3:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            read(&stage2, "stage2"),
            read(&stage3, "stage3"),
            "stage2 and stage3 are not byte-identical"
        );

        StagePaths {
            stage1,
            stage2,
            stage3,
        }
    })
}

fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run_version(compiler: &Path) -> String {
    let output = Command::new(compiler)
        .arg("--version")
        .env("PATH", "")
        .output()
        .expect("run --version");
    assert!(
        output.status.success(),
        "--version failed for {}:\n{}{}",
        compiler.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn run_diag_digest(compiler: &Path, source: &Path) -> Output {
    Command::new(compiler)
        .arg("--diag-digest")
        .arg(source)
        .env("PATH", "")
        .output()
        .expect("run --diag-digest")
}

#[test]
fn bootstrap_stage2_and_stage3_reach_fixed_point() {
    let _guard = serial();
    let paths = stage_paths();

    let stage1_version = run_version(&paths.stage1);
    let stage2_version = run_version(&paths.stage2);
    let stage3_version = run_version(&paths.stage3);
    assert_eq!(stage1_version, stage2_version, "stage1/stage2 version mismatch");
    assert_eq!(stage2_version, stage3_version, "stage2/stage3 version mismatch");
    assert!(
        stage1_version.contains("0.5.171.0"),
        "unexpected bootstrap version: {stage1_version:?}"
    );

    // The bootstrap must still accept its own module graph with zero
    // diagnostics; identical binaries must also agree on the digest output.
    let entry = entry_point();
    let stage2 = run_diag_digest(&paths.stage2, &entry);
    let stage3 = run_diag_digest(&paths.stage3, &entry);
    assert!(
        stage2.status.success(),
        "stage2 self-check failed:\n{}{}",
        String::from_utf8_lossy(&stage2.stdout),
        String::from_utf8_lossy(&stage2.stderr)
    );
    assert!(
        stage2.stdout.is_empty(),
        "stage2 self-check reported diagnostics:\n{}",
        String::from_utf8_lossy(&stage2.stdout)
    );
    assert_eq!(stage2.status.success(), stage3.status.success());
    assert_eq!(stage2.stdout, stage3.stdout);
    assert_eq!(stage2.stderr, stage3.stderr);
}

/// M24 first slice: the bootstrap no longer accepts the removed LLVM output
/// options. They must fail closed with exit code 2 before writing anything.
#[test]
fn bootstrap_rejects_removed_llvm_options() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("removed-llvm-options");
    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run")
        .join("ok")
        .join("hello.tess");

    for option in ["--emit-llvm", "--llvm-only"] {
        let output_path = dir.join("removed");
        let result = Command::new(&paths.stage1)
            .arg("build")
            .arg(option)
            .arg("-o")
            .arg(&output_path)
            .arg(&source)
            .env("PATH", "")
            .output()
            .expect("run bootstrap with a removed option");
        assert_eq!(
            result.status.code(),
            Some(2),
            "{option} must exit 2:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("LLVM output was removed in v0.5"),
            "{option} must print the migration hint, got:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            !output_path.exists(),
            "{option} must not write the output binary"
        );
        assert!(
            !output_path.with_extension("ll").exists(),
            "{option} must not write a `.ll` file"
        );
    }

    let test_result = Command::new(&paths.stage1)
        .arg("test")
        .arg("--emit-llvm")
        .arg(&source)
        .env("PATH", "")
        .output()
        .expect("run bootstrap test with a removed option");
    assert_eq!(
        test_result.status.code(),
        Some(2),
        "test --emit-llvm must exit 2:\n{}{}",
        String::from_utf8_lossy(&test_result.stdout),
        String::from_utf8_lossy(&test_result.stderr)
    );
    assert!(
        String::from_utf8_lossy(&test_result.stderr)
            .contains("LLVM output was removed in v0.5"),
        "test --emit-llvm must print the migration hint, got:\n{}",
        String::from_utf8_lossy(&test_result.stderr)
    );
}

/// Fixtures the bootstrap compiler cannot build yet. Each entry is relative to
/// `compiler/tests/fixtures/run/` without the `.tess` extension. When a later
/// slice closes one of these gaps, remove it here — the baseline test then
/// requires the fixture to build successfully.
const KNOWN_UNSUPPORTED: &[&str] = &[];

fn corpus_fixtures() -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read corpus dir {}: {error}", dir.display()))
            .map(|entry| entry.expect("corpus entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) == Some("err") {
                    continue;
                }
                walk(&path, base, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("tess") {
                let name = path
                    .strip_prefix(base)
                    .expect("fixture under corpus root")
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, path));
            }
        }
    }

    let base = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("run");
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    out
}

#[test]
fn bootstrap_corpus_baseline_matches_stage2_and_stage3() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("corpus");

    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for (name, source) in corpus_fixtures() {
        let stem = name.replace('/', "-");
        let stage2_out = dir.join(format!("stage2-{stem}"));
        let stage2 = build_with(&paths.stage2, &source, &stage2_out);
        let stage3_out = dir.join(format!("stage3-{stem}"));
        let stage3 = build_with(&paths.stage3, &source, &stage3_out);

        assert_eq!(
            stage2.status.success(),
            stage3.status.success(),
            "stage2/stage3 disagree on `{name}`\nstage2 stderr:\n{}\nstage3 stderr:\n{}",
            String::from_utf8_lossy(&stage2.stderr),
            String::from_utf8_lossy(&stage3.stderr)
        );

        if stage2.status.success() {
            successes.push(name);
        } else {
            failures.push(name);
        }
    }

    successes.sort();
    failures.sort();
    let mut expected: Vec<String> = KNOWN_UNSUPPORTED.iter().map(|s| s.to_string()).collect();
    expected.sort();

    assert_eq!(
        failures, expected,
        "bootstrap corpus failure baseline changed; update KNOWN_UNSUPPORTED when a slice closes a gap"
    );
    assert_eq!(
        successes.len(),
        43,
        "expected 43 buildable run fixtures, got {}:\n{}",
        successes.len(),
        successes.join("\n")
    );
}

// ---------------------------------------------------------------------------
// M23D second slice: bootstrap cdylib code generation
// ---------------------------------------------------------------------------

fn cdylib_fixture(name: &str) -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("cdylib")
        .join(name)
}

/// Build one cdylib fixture with the bootstrap compiler through the
/// self-hosted MIR/object/`tess-link --shared` path. `PATH` is empty: no
/// clang, `as` or `cc` may be involved.
fn bootstrap_cdylib(compiler: &Path, name: &str, dist: &Path, extra: &[&str]) -> Output {
    fs::create_dir_all(dist.join(name)).expect("create cdylib dist dir");
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("--lib")
        .arg("--emit-asm")
        .args(extra)
        .arg("--manifest")
        .arg(cdylib_fixture(name).join("tess.toml"))
        .arg("-o")
        .arg(dist)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    command.output().expect("run bootstrap cdylib build")
}

fn reference_cdylib(name: &str, dist: &Path, extra: &[&str]) -> Output {
    fs::create_dir_all(dist.join(name)).expect("create cdylib dist dir");
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--lib")
        .arg("--emit-asm")
        .args(extra)
        .arg("--manifest")
        .arg(cdylib_fixture(name).join("tess.toml"))
        .arg("-o")
        .arg(dist)
        .output()
        .expect("run reference cdylib build")
}

#[test]
fn bootstrap_cdylib_matches_reference_and_verifies() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("cdylib");

    for name in ["math", "point", "flags"] {
        let boot_dist = dir.join("boot");
        let ref_dist = dir.join("ref");
        let boot = bootstrap_cdylib(&paths.stage1, name, &boot_dist, &[]);
        assert!(
            boot.status.success(),
            "bootstrap cdylib `{name}` failed:\n{}{}",
            String::from_utf8_lossy(&boot.stdout),
            String::from_utf8_lossy(&boot.stderr)
        );
        let reference = reference_cdylib(name, &ref_dist, &[]);
        assert!(
            reference.status.success(),
            "reference cdylib `{name}` failed:\n{}{}",
            String::from_utf8_lossy(&reference.stdout),
            String::from_utf8_lossy(&reference.stderr)
        );

        let boot_s = boot_dist.join(name).join(format!("{name}.s"));
        let ref_s = ref_dist.join(name).join(format!("{name}.s"));
        assert_eq!(
            read(&boot_s, "bootstrap assembly"),
            read(&ref_s, "reference assembly"),
            "`{name}.s` differs between the bootstrap and the reference compiler"
        );

        let boot_so = boot_dist.join(name).join(format!("{name}.so"));
        let ref_so = ref_dist.join(name).join(format!("{name}.so"));
        assert_eq!(
            read(&boot_so, "bootstrap shared object"),
            read(&ref_so, "reference shared object"),
            "`{name}.so` differs between the bootstrap and the reference compiler"
        );

        // The bootstrap-produced manifest and library pass the static ABI
        // check (exports, hash, ABI version).
        let verify = Command::new(env!("CARGO_BIN_EXE_tessrc"))
            .arg("abi")
            .arg("verify")
            .arg(boot_dist.join(name).join(format!("{name}.tessabi.json")))
            .arg("--library")
            .arg(&boot_so)
            .output()
            .expect("run abi verify");
        let stdout = String::from_utf8_lossy(&verify.stdout);
        assert!(
            verify.status.success() && stdout.starts_with("ok:"),
            "abi verify failed for bootstrap `{name}`:\n{}{}",
            stdout,
            String::from_utf8_lossy(&verify.stderr)
        );
    }

    // `--debug` and `--link-arg` fail closed for shared objects and leave no
    // half-written library behind.
    for extra in [vec!["--debug"], vec!["--link-arg=-ldl"]] {
        let dist = dir.join("negative");
        let output = bootstrap_cdylib(&paths.stage1, "math", &dist, &extra);
        assert_eq!(
            output.status.code(),
            Some(1),
            "bootstrap cdylib with {extra:?} must fail with exit 1:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("E4020"),
            "expected E4020 for {extra:?}, got:\n{stderr}"
        );
        assert!(
            !dist.join("math").join("math.so").exists(),
            "a failed cdylib build must not leave `math.so` behind"
        );
    }
}

// ---------------------------------------------------------------------------
// M23D third slice: bootstrap plugin bridge mirror
// ---------------------------------------------------------------------------

fn plugin_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("plugins")
        .join("dyn")
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create plugin project dir");
    for entry in fs::read_dir(source).expect("read plugin fixture") {
        let entry = entry.expect("plugin fixture entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy plugin fixture file");
        }
    }
}

fn set_plugin_mode(project: &Path, mode: &str) {
    let manifest = fs::read_to_string(project.join("tess.toml")).expect("read manifest");
    let updated = manifest.replace(
        "plugin-mode = \"dynamic\"",
        &format!("plugin-mode = \"{mode}\""),
    );
    fs::write(project.join("tess.toml"), updated).expect("write manifest");
}

/// Bootstrap plugin host build: empty `PATH` and absolute self-hosted tools.
fn bootstrap_plugin_build(
    compiler: &Path,
    project: &Path,
    output: &Path,
    source: &Path,
    extra: &[&str],
) -> Output {
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("--manifest")
        .arg(project.join("tess.toml"))
        .args(extra)
        .arg("-o")
        .arg(output)
        .arg(source)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    command.output().expect("run bootstrap plugin build")
}

fn reference_plugin_build(project: &Path, source: &Path, extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command
        .arg("build")
        .arg("--manifest")
        .arg(project.join("tess.toml"))
        .args(extra)
        .arg(source)
        .env("PATH", "");
    command.output().expect("run reference plugin build")
}

#[test]
fn bootstrap_plugin_matches_reference_and_runs() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("plugin");

    for mode in ["dynamic", "static"] {
        let project = dir.join(mode);
        copy_tree(&plugin_fixture(), &project);
        if mode == "static" {
            set_plugin_mode(&project, "static");
        }
        let output_path = project.join("host").join("src").join("main");
        let main_source = project.join("host").join("src").join("main.tess");

        // Bootstrap build through MIR + self-hosted assembler + `tess-link`.
        let boot = bootstrap_plugin_build(&paths.stage1, &project, &output_path,
            &main_source, &["--emit-asm"]);
        assert!(
            boot.status.success(),
            "bootstrap {mode} plugin build failed:\n{}{}",
            String::from_utf8_lossy(&boot.stdout),
            String::from_utf8_lossy(&boot.stderr)
        );
        let boot_asm = read(&output_path.with_extension("s"), "bootstrap host assembly");
        let so_path = project
            .join("dist")
            .join("math")
            .join("x86_64-unknown-linux-gnu")
            .join("math.so");
        let boot_so = if mode == "dynamic" {
            Some(read(&so_path, "bootstrap plugin library"))
        } else {
            assert!(!project.join("dist").exists(), "static mode must not create dist/");
            None
        };
        let boot_plugin_asm = if mode == "dynamic" {
            Some(read(&so_path.with_extension("s"), "bootstrap plugin assembly"))
        } else {
            None
        };

        // Run the bootstrap-built host before the reference build replaces it.
        let boot_run = Command::new(&output_path)
            .current_dir(&project)
            .output()
            .expect("run bootstrap plugin host");
        assert_eq!(boot_run.status.code(), Some(0));
        let boot_stdout =
            String::from_utf8_lossy(&boot_run.stdout).replace("\r\n", "\n");
        assert_eq!(boot_stdout, "3\nHello, 4!\n7\n");

        // MIR compared without the bridge functions (the reference emits the
        // host plus extern mapping only for `--emit-mir`).
        let boot_mir = project.join("host").join("src").join("mir-boot");
        let boot_mir_out = bootstrap_plugin_build(&paths.stage1, &project, &boot_mir,
            &main_source, &["--emit-mir", "--no-link"]);
        assert!(
            boot_mir_out.status.success(),
            "bootstrap {mode} emit-mir failed:\n{}{}",
            String::from_utf8_lossy(&boot_mir_out.stdout),
            String::from_utf8_lossy(&boot_mir_out.stderr)
        );
        let ref_mir = project.join("host").join("src").join("mir-ref");
        let ref_mir_text = ref_mir.to_string_lossy().to_string();
        let ref_mir_out = reference_plugin_build(&project, &main_source,
            &["--emit-mir", "--no-link", "-o", ref_mir_text.as_str()]);
        assert!(
            ref_mir_out.status.success(),
            "reference {mode} emit-mir failed:\n{}{}",
            String::from_utf8_lossy(&ref_mir_out.stdout),
            String::from_utf8_lossy(&ref_mir_out.stderr)
        );
        assert_eq!(
            read(&boot_mir.with_extension("mir"), "bootstrap plugin MIR"),
            read(&ref_mir.with_extension("mir"), "reference plugin MIR"),
            "`{mode}` plugin host MIR differs between the bootstrap and the reference"
        );

        // Reference build (default output path = source stem) and comparison.
        let reference = reference_plugin_build(&project, &main_source, &["--emit-asm"]);
        assert!(
            reference.status.success(),
            "reference {mode} plugin build failed:\n{}{}",
            String::from_utf8_lossy(&reference.stdout),
            String::from_utf8_lossy(&reference.stderr)
        );
        assert_eq!(
            boot_asm,
            read(&output_path.with_extension("s"), "reference host assembly"),
            "`{mode}` host assembly differs between the bootstrap and the reference"
        );
        if let Some(so) = boot_so {
            assert_eq!(
                so,
                read(&so_path, "reference plugin library"),
                "`{mode}` plugin library differs between the bootstrap and the reference"
            );
        }
        if let Some(asm) = boot_plugin_asm {
            assert_eq!(
                asm,
                read(&so_path.with_extension("s"), "reference plugin assembly"),
                "`{mode}` plugin assembly differs between the bootstrap and the reference"
            );
        }
        let ref_run = Command::new(&output_path)
            .current_dir(&project)
            .output()
            .expect("run reference plugin host");
        assert_eq!(ref_run.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&ref_run.stdout).replace("\r\n", "\n"),
            boot_stdout
        );

        // Panic round-trip exercises the dynamic error block
        // (`tess_bridge_from_status_view`) and the static panic guard.
        let panic_source = project.join("host").join("src").join("panic.tess");
        let panic_output = project.join("host").join("src").join("panic");
        let boot_panic = bootstrap_plugin_build(&paths.stage1, &project, &panic_output,
            &panic_source, &["--emit-asm"]);
        assert!(
            boot_panic.status.success(),
            "bootstrap {mode} panic build failed:\n{}{}",
            String::from_utf8_lossy(&boot_panic.stdout),
            String::from_utf8_lossy(&boot_panic.stderr)
        );
        let boot_panic_asm = read(&panic_output.with_extension("s"),
            "bootstrap panic assembly");
        let boot_panic_run = Command::new(&panic_output)
            .current_dir(&project)
            .output()
            .expect("run bootstrap panic host");
        assert_eq!(
            String::from_utf8_lossy(&boot_panic_run.stdout).replace("\r\n", "\n"),
            "caught code=1104\n"
        );
        let ref_panic = reference_plugin_build(&project, &panic_source, &["--emit-asm"]);
        assert!(
            ref_panic.status.success(),
            "reference {mode} panic build failed:\n{}{}",
            String::from_utf8_lossy(&ref_panic.stdout),
            String::from_utf8_lossy(&ref_panic.stderr)
        );
        assert_eq!(
            boot_panic_asm,
            read(&panic_output.with_extension("s"), "reference panic assembly"),
            "`{mode}` panic host assembly differs between the bootstrap and the reference"
        );
        let ref_panic_run = Command::new(&panic_output)
            .current_dir(&project)
            .output()
            .expect("run reference panic host");
        assert_eq!(
            String::from_utf8_lossy(&ref_panic_run.stdout).replace("\r\n", "\n"),
            "caught code=1104\n"
        );
    }

    // `--debug` plugin builds fail closed with `E4020` and leave no host.
    let project = dir.join("dynamic");
    let debug_output = project.join("host").join("src").join("debug-main");
    let debug = bootstrap_plugin_build(&paths.stage1, &project, &debug_output,
        &project.join("host").join("src").join("main.tess"), &["--debug"]);
    assert_eq!(
        debug.status.code(),
        Some(1),
        "bootstrap plugin --debug must fail with exit 1:\n{}{}",
        String::from_utf8_lossy(&debug.stdout),
        String::from_utf8_lossy(&debug.stderr)
    );
    assert!(
        String::from_utf8_lossy(&debug.stderr).contains("E4020"),
        "expected E4020 for plugin --debug, got:\n{}",
        String::from_utf8_lossy(&debug.stderr)
    );
    assert!(
        !debug_output.exists(),
        "a failed plugin build must not leave a host executable behind"
    );
}
