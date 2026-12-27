//! v0.5 M23D fourth slice: bootstrap plugin bridge on Windows x64.
//!
//! The third M23D slice mirrored `compiler/src/bridge.rs` for Linux x86-64
//! SysV only; the Windows self-hosted plugin host and plugin library build
//! failed closed with `E4020`. This slice adds the Win64 path:
//!
//! * the bootstrap plugin library build writes a COFF object and links a
//!   PE32+ `.dll` through `tess-link --shared`;
//! * dynamic bridges pass 16-byte `TessStrView`/`TessSliceView` aggregates by
//!   reference through `tess_alloc`/`tess_free` and use the Win64 bridge
//!   helpers;
//! * plugin hosts emit file-local `source_loc` lines, so the merged module
//!   graph matches the reference `.mir`/`.s` byte for byte.
//!
//! `PATH` is emptied, `TESS_AS`/`TESS_CC` point at missing files, and the
//! `dist/` directory is pre-created so the compiler never shells out (the
//! shared `abi_mkdir` helper uses `cmd` and is exercised elsewhere).
//!
//! The sixth slice closes the Windows fixed point: the bootstrap `build` object
//! path localises `source_loc` lines like the `--emit-*` paths, and the AST
//! parser gives an `if` statement its own span instead of the following
//! token's. Stage1, stage2 and stage3 must then be byte-identical, and the
//! bootstrap must build the whole run corpus.
//!
//! These tests build the bootstrap stage1 (memory-heavy) and are meant to run
//! with `--test-threads=1`; the `SERIAL` lock keeps them from building stages
//! concurrently.

#![cfg(all(windows, target_arch = "x86_64"))]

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
        "tess-m23d-windows-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn runtime_archive() -> PathBuf {
    repo_root()
        .join("runtime")
        .join("prebuilt")
        .join("x86_64-pc-windows-msvc")
        .join("tessrt.lib")
}

fn entry_point() -> PathBuf {
    repo_root()
        .join("compiler-tess")
        .join("src")
        .join("90_main.tess")
}

/// Build the Windows runtime archive once, then stage1 with the reference
/// compiler (empty `PATH`: the reference links through the library API).
fn stage1() -> &'static PathBuf {
    static STAGE1: OnceLock<PathBuf> = OnceLock::new();
    STAGE1.get_or_init(|| {
        let mut runtime = Command::new(env!("CARGO_BIN_EXE_tessrc"));
        runtime.arg("build-runtime").env("PATH", "");
        let runtime = memguard::output_limited(&mut runtime, memory_cap_mb())
            .expect("run tessrc build-runtime");
        assert!(
            runtime.status.success(),
            "runtime build failed:\n{}{}",
            String::from_utf8_lossy(&runtime.stdout),
            String::from_utf8_lossy(&runtime.stderr)
        );
        assert!(runtime_archive().is_file(), "tessrt.lib missing");

        let dir = temp_dir("stage1");
        let output = dir.join("tessc.exe");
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
        output
    })
}

fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

/// `abi_mkdir` now creates directories natively (v0.6.8), so pre-creating the
/// output directories is only a convenience for the empty-`PATH` plugin
/// builds; the compiler no longer shells out to `cmd`.
fn precreate_plugin_dirs(project: &Path) {
    fs::create_dir_all(project.join("host").join("src"))
        .expect("create plugin output dir");
    fs::create_dir_all(project.join("dist").join("math"))
        .expect("create plugin dist dir");
}

fn bootstrap_build(
    compiler: &Path,
    project: &Path,
    source: &Path,
    extra: &[&str],
    output: Option<&Path>,
) -> Output {
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .arg("--manifest")
        .arg(project.join("tess.toml"))
        .args(extra);
    if let Some(output) = output {
        command.arg("-o").arg(output);
    }
    command
        .arg(source)
        .current_dir(project)
        .env("PATH", "")
        .env("TESS_AS", project.join("missing-as"))
        .env("TESS_CC", project.join("missing-cc"))
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run bootstrap plugin build")
}

fn reference_build(project: &Path, source: &Path, extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command
        .arg("build")
        .arg("--manifest")
        .arg(project.join("tess.toml"))
        .args(extra)
        .arg(source)
        .current_dir(project)
        .env("PATH", "");
    memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run reference plugin build")
}

fn run_exe(path: &Path, project: &Path) -> Output {
    Command::new(path)
        .current_dir(project)
        .output()
        .expect("run plugin host")
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn read(path: &Path, what: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("read {what} ({}): {error}", path.display()))
}

/// Replace the `.byte` line that encodes the dynamic plugin library path with
/// a placeholder. The reference canonicalises the built DLL path to a
/// `\\?\C:\...` verbatim name, while the bootstrap keeps the manifest-derived
/// `C:\...` path; both are the same file, so only this literal differs.
fn normalize_plugin_path(asm: &str) -> (String, usize) {
    const MATH_DLL: &str = "109, 97, 116, 104, 46, 48, 46, 51, 46, 48, 46, 100, 108, 108";
    let mut replaced = 0;
    let normalized = asm
        .lines()
        .map(|line| {
            if line.trim_start().starts_with(".byte") && line.contains(MATH_DLL) {
                replaced += 1;
                "<plugin-lib>".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    (normalized, replaced)
}

fn plugin_dll(project: &Path) -> PathBuf {
    project
        .join("host")
        .join("src")
        .join("math.0.3.0.dll")
}

#[test]
fn bootstrap_plugin_bridge_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("plugin");

    for mode in ["dynamic", "static"] {
        let project = dir.join(mode);
        copy_tree(&plugin_fixture(), &project);
        if mode == "static" {
            set_plugin_mode(&project, "static");
        } else {
            precreate_plugin_dirs(&project);
        }
        let main_source = project.join("host").join("src").join("main.tess");
        let host_stem = project.join("host").join("src").join("main");

        // Bootstrap host build through MIR + self-hosted assembler + link.
        let boot = bootstrap_build(compiler, &project, &main_source, &["--emit-asm"], None);
        assert!(
            boot.status.success(),
            "bootstrap {mode} plugin build failed:\n{}{}",
            text(&boot),
            stderr(&boot)
        );
        let boot_asm = read(&host_stem.with_extension("s"), "bootstrap host assembly");
        let dll = plugin_dll(&project);
        let boot_dll = if mode == "dynamic" {
            assert!(dll.is_file(), "bootstrap plugin DLL missing");
            Some(read(&dll, "bootstrap plugin library"))
        } else {
            assert!(!project.join("dist").exists(), "static mode must not create dist/");
            None
        };
        let boot_plugin_asm = if mode == "dynamic" {
            Some(read(&dll.with_extension("s"), "bootstrap plugin assembly"))
        } else {
            None
        };

        let boot_run = run_exe(&host_stem.with_extension("exe"), &project);
        assert_eq!(boot_run.status.code(), Some(0));
        let boot_stdout = text(&boot_run);
        assert_eq!(boot_stdout, "3\nHello, 4!\n7\n");

        // MIR (without the bridge functions on both sides).
        let boot_mir = project.join("host").join("src").join("mir-boot");
        let boot_mir_out = bootstrap_build(
            compiler,
            &project,
            &main_source,
            &["--emit-mir", "--no-link"],
            Some(&boot_mir),
        );
        assert!(
            boot_mir_out.status.success(),
            "bootstrap {mode} emit-mir failed:\n{}{}",
            text(&boot_mir_out),
            stderr(&boot_mir_out)
        );
        let ref_mir = project.join("host").join("src").join("mir-ref");
        let ref_mir_out = reference_build(
            &project,
            &main_source,
            &[
                "--emit-mir",
                "--no-link",
                "-o",
                ref_mir.to_str().expect("mir path"),
            ],
        );
        assert!(
            ref_mir_out.status.success(),
            "reference {mode} emit-mir failed:\n{}{}",
            text(&ref_mir_out),
            stderr(&ref_mir_out)
        );
        assert_eq!(
            read(&boot_mir.with_extension("mir"), "bootstrap plugin MIR"),
            read(&ref_mir.with_extension("mir"), "reference plugin MIR"),
            "`{mode}` plugin host MIR differs between the bootstrap and the reference"
        );

        // Reference build (default output = source stem) and comparison.
        let reference = reference_build(&project, &main_source, &["--emit-asm"]);
        assert!(
            reference.status.success(),
            "reference {mode} plugin build failed:\n{}{}",
            text(&reference),
            stderr(&reference)
        );
        let ref_asm = String::from_utf8_lossy(&read(
            &host_stem.with_extension("s"),
            "reference host assembly",
        ))
        .replace("\r\n", "\n");
        let boot_asm_text = String::from_utf8_lossy(&boot_asm).replace("\r\n", "\n");
        if mode == "dynamic" {
            let (boot_normalized, boot_paths) = normalize_plugin_path(&boot_asm_text);
            let (ref_normalized, ref_paths) = normalize_plugin_path(&ref_asm);
            assert_eq!(boot_paths, 1, "bootstrap assembly must embed one plugin path");
            assert_eq!(ref_paths, 1, "reference assembly must embed one plugin path");
            assert_eq!(
                boot_normalized, ref_normalized,
                "`{mode}` host assembly differs between the bootstrap and the reference"
            );
        } else {
            assert_eq!(
                boot_asm_text, ref_asm,
                "`{mode}` host assembly differs between the bootstrap and the reference"
            );
        }
        if let Some(dll_bytes) = boot_dll {
            assert_eq!(
                dll_bytes,
                read(&dll, "reference plugin library"),
                "`{mode}` plugin library differs between the bootstrap and the reference"
            );
        }
        if let Some(plugin_asm) = boot_plugin_asm {
            assert_eq!(
                plugin_asm,
                read(&dll.with_extension("s"), "reference plugin assembly"),
                "`{mode}` plugin assembly differs between the bootstrap and the reference"
            );
        }
        let ref_run = run_exe(&host_stem.with_extension("exe"), &project);
        assert_eq!(ref_run.status.code(), Some(0));
        assert_eq!(text(&ref_run), boot_stdout);

        // Panic round-trip exercises the dynamic error block
        // (`tess_bridge_from_status_view`) and the static panic guard.
        let panic_source = project.join("host").join("src").join("panic.tess");
        let panic_stem = project.join("host").join("src").join("panic");
        let boot_panic = bootstrap_build(compiler, &project, &panic_source, &["--emit-asm"], None);
        assert!(
            boot_panic.status.success(),
            "bootstrap {mode} panic build failed:\n{}{}",
            text(&boot_panic),
            stderr(&boot_panic)
        );
        let boot_panic_asm = read(&panic_stem.with_extension("s"), "bootstrap panic assembly");
        let boot_panic_run = run_exe(&panic_stem.with_extension("exe"), &project);
        assert_eq!(text(&boot_panic_run), "caught code=1104\n");
        let ref_panic = reference_build(&project, &panic_source, &["--emit-asm"]);
        assert!(
            ref_panic.status.success(),
            "reference {mode} panic build failed:\n{}{}",
            text(&ref_panic),
            stderr(&ref_panic)
        );
        let ref_panic_text = String::from_utf8_lossy(&read(
            &panic_stem.with_extension("s"),
            "reference panic assembly",
        ))
        .replace("\r\n", "\n");
        let boot_panic_text =
            String::from_utf8_lossy(&boot_panic_asm).replace("\r\n", "\n");
        if mode == "dynamic" {
            let (boot_normalized, _) = normalize_plugin_path(&boot_panic_text);
            let (ref_normalized, _) = normalize_plugin_path(&ref_panic_text);
            assert_eq!(
                boot_normalized, ref_normalized,
                "`{mode}` panic host assembly differs between the bootstrap and the reference"
            );
        } else {
            assert_eq!(
                boot_panic_text, ref_panic_text,
                "`{mode}` panic host assembly differs between the bootstrap and the reference"
            );
        }
        let ref_panic_run = run_exe(&panic_stem.with_extension("exe"), &project);
        assert_eq!(text(&ref_panic_run), "caught code=1104\n");
    }

    // `--debug` plugin builds fail closed with `E4020` and leave no host.
    let project = dir.join("dynamic");
    let debug_output = project.join("host").join("src").join("debug-main");
    let debug = bootstrap_build(
        compiler,
        &project,
        &project.join("host").join("src").join("main.tess"),
        &["--debug"],
        Some(&debug_output),
    );
    assert_eq!(
        debug.status.code(),
        Some(1),
        "bootstrap plugin --debug must fail with exit 1:\n{}{}",
        text(&debug),
        stderr(&debug)
    );
    assert!(
        stderr(&debug).contains("E4020"),
        "expected E4020 for plugin --debug, got:\n{}",
        stderr(&debug)
    );
    assert!(
        !debug_output.exists(),
        "a failed plugin build must not leave a host executable behind"
    );
}

// ---------------------------------------------------------------------------
// M23D sixth slice: Windows stage1 -> stage2 -> stage3 fixed point
// ---------------------------------------------------------------------------

/// Build one compiler stage with another stage through the self-developed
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

fn reference_emit(extra: &[&str], output: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command
        .arg("build")
        .args(extra)
        .arg("--no-link")
        .arg("-o")
        .arg(output)
        .arg(entry_point())
        .env("PATH", "");
    memguard::output_limited(&mut command, memory_cap_mb()).expect("run reference emit")
}

fn bootstrap_emit(compiler: &Path, extra: &[&str], output: &Path) -> Output {
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .args(extra)
        .arg("--no-link")
        .arg("-o")
        .arg(output)
        .arg(entry_point())
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive());
    memguard::output_limited(&mut command, memory_cap_mb())
        .expect("run bootstrap emit")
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
        let stage1 = stage1().clone();

        let stage2 = dir.join("tess-stage2.exe");
        let result = build_with(&stage1, &entry_point(), &stage2);
        assert!(
            result.status.success(),
            "stage1 failed to build stage2:\n{}{}",
            text(&result),
            stderr(&result)
        );
        assert_eq!(
            read(&stage1, "stage1"),
            read(&stage2, "stage2"),
            "stage1 and stage2 are not byte-identical"
        );

        let stage3 = dir.join("tess-stage3.exe");
        let result = build_with(&stage2, &entry_point(), &stage3);
        assert!(
            result.status.success(),
            "stage2 failed to build stage3:\n{}{}",
            text(&result),
            stderr(&result)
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

/// The bootstrap self-build must reproduce the reference `--emit-mir`,
/// `--emit-asm` and `--emit-obj` output byte for byte: the merged module
/// graph's global line windows are localised back to file-local `source_loc`
/// lines.
#[test]
fn bootstrap_self_build_emit_matches_reference() {
    let _guard = serial();
    let paths = stage_paths();
    let dir = temp_dir("self-emit");

    for (label, flag) in [
        ("mir", "--emit-mir"),
        ("asm", "--emit-asm"),
        ("obj", "--emit-obj"),
    ] {
        let extension = match label {
            "mir" => "mir",
            "asm" => "s",
            _ => "obj",
        };
        let reference = dir.join(format!("reference-{label}"));
        let result = reference_emit(&[flag], &reference);
        assert!(
            result.status.success(),
            "reference {flag} failed:\n{}{}",
            text(&result),
            stderr(&result)
        );
        let bootstrap = dir.join(format!("bootstrap-{label}"));
        let result = bootstrap_emit(&paths.stage1, &[flag], &bootstrap);
        assert!(
            result.status.success(),
            "bootstrap {flag} failed:\n{}{}",
            text(&result),
            stderr(&result)
        );
        assert_eq!(
            read(&reference.with_extension(extension), "reference emit"),
            read(&bootstrap.with_extension(extension), "bootstrap emit"),
            "bootstrap self-build `{flag}` differs from the reference"
        );
    }
}

#[test]
fn bootstrap_stage2_and_stage3_reach_fixed_point() {
    let _guard = serial();
    let paths = stage_paths();

    let version = |compiler: &Path| -> String {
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
    };

    let stage1_version = version(&paths.stage1);
    assert_eq!(stage1_version, version(&paths.stage2));
    assert_eq!(stage1_version, version(&paths.stage3));
    assert!(
        stage1_version.contains("0.6.18.0"),
        "unexpected bootstrap version: {stage1_version:?}"
    );

    let digest = |compiler: &Path| -> Output {
        Command::new(compiler)
            .arg("--diag-digest")
            .arg(entry_point())
            .env("PATH", "")
            .output()
            .expect("run --diag-digest")
    };
    let stage2 = digest(&paths.stage2);
    let stage3 = digest(&paths.stage3);
    assert!(
        stage2.status.success(),
        "stage2 self-check failed:\n{}{}",
        text(&stage2),
        stderr(&stage2)
    );
    assert!(
        stage2.stdout.is_empty(),
        "stage2 self-check reported diagnostics:\n{}",
        text(&stage2)
    );
    assert_eq!(stage2.stdout, stage3.stdout);
    assert_eq!(stage2.stderr, stage3.stderr);
}

/// Fixtures the bootstrap compiler cannot build on Windows yet. Empty since
/// the sixth slice; a later gap must be listed here explicitly.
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
        let stage2_out = dir.join(format!("stage2-{stem}.exe"));
        let stage2 = build_with(&paths.stage2, &source, &stage2_out);
        let stage3_out = dir.join(format!("stage3-{stem}.exe"));
        let stage3 = build_with(&paths.stage3, &source, &stage3_out);

        assert_eq!(
            stage2.status.success(),
            stage3.status.success(),
            "stage2/stage3 disagree on `{name}`\nstage2 stderr:\n{}\nstage3 stderr:\n{}",
            stderr(&stage2),
            stderr(&stage3)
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
// M23C twenty-eighth slice: `std::vec` module-qualified calls
// ---------------------------------------------------------------------------

fn std_vec_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_vec.tess")
}

fn emit_via(compiler: &Path, extra: &[&str], source: &Path, output: &Path) -> Output {
    let mut command = Command::new(compiler);
    command
        .arg("build")
        .args(extra)
        .arg("--no-link")
        .arg("-o")
        .arg(output)
        .arg(source)
        .env("PATH", "");
    memguard::output_limited(&mut command, memory_cap_mb()).expect("run emit")
}

#[test]
fn bootstrap_std_vec_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-vec");
    let source = std_vec_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the std::vec fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap std::vec build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap std::vec app failed: {}",
        stderr(&run)
    );
    assert_eq!(
        text(&run),
        "len 3\nget 3\npop 4\nhas true\nslice 2 2\nempty false\nwords a b\n"
    );
}

fn std_map_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map.tess")
}

const STD_MAP_OUTPUT: &str = "len 2\nget 2\nmissing true\nkeys a b\nafter 1\ngone true\n\
name ten\nflag true\nratio 0.5\nmark x\nbyte 200\nempty 0 true\n";

#[test]
fn bootstrap_std_map_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-map");
    let source = std_map_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the std::map fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap std::map build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap std::map app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STD_MAP_OUTPUT);
}

#[test]
fn bootstrap_std_map_unsupported_key_and_value_fail_closed() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-map-bad");
    for (label, source_text) in [
        (
            "key",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<Bool, Int> = map::new();\n\
             \x20   map::insert(values, true, 1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "value",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<String, Int32> = map::new();\n\
             \x20   map::insert(values, \"a\", 1);\n\
             \x20   return;\n\
             }\n",
        ),
    ] {
        let source = dir.join(format!("std_map_bad_{label}.tess"));
        fs::write(&source, source_text).expect("write unsupported map fixture");
        let output = dir.join(format!("neg-{label}"));
        let result = emit_via(compiler, &["--emit-mir"], &source, &output);
        assert_eq!(
            result.status.code(),
            Some(1),
            "`std::map` unsupported {label} must exit 1:\n{}{}",
            text(&result),
            stderr(&result)
        );
        assert!(
            !output.with_extension("mir").exists(),
            "failed compilation must not leave a partial MIR file"
        );
    }
}

// ---------------------------------------------------------------------------
// M23C thirtieth slice: `Map` method syntax and `Map::new()`
// ---------------------------------------------------------------------------

fn std_map_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map_methods.tess")
}

#[test]
fn bootstrap_std_map_methods_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-map-methods");
    let source = std_map_methods_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the Map method fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Map method build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap Map method app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STD_MAP_OUTPUT);
}

fn std_map_strings_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_map_strings.tess")
}

const STD_MAP_STRINGS_OUTPUT: &str = "get v1 k1\nkeys k1 k1\nreplace v22\nafter k1 v1\n\
gone true\nborrowed b2\nnum num 0\nempty 0 0\n";

#[test]
fn bootstrap_std_map_strings_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-map-strings");
    let source = std_map_strings_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the Map string fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Map string build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap Map string app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STD_MAP_STRINGS_OUTPUT);
}

fn agg_array_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_array_map_reclaim.tess")
}

fn agg_array_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("agg_array_map_reclaim_memory.tess")
}

const AGG_ARRAY_MAP_RECLAIM_OUTPUT: &str = "literal 2 30 40\ncopy 50 50\n\
borrow 60 60 60\nloop 0 100\nloop 1 110\nloop 2 120\nreturn 2 20\n\
nested 1 70 1\noption 2 80\noption2 none\nenum 2\nenum-has 90\nenum2 empty\n\
repeat 2 110\nmutate 2 140 130\ndone\n";

#[test]
fn bootstrap_agg_array_map_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("agg-array-map-reclaim");
    let source = agg_array_map_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the aggregate array fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap aggregate array build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap aggregate array app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), AGG_ARRAY_MAP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_agg_array_map_reclaim_releases_elements_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("agg-array-map-reclaim-memory");
    let source = agg_array_map_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap aggregate array memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 150k iterations build arrays of map-carrying aggregate elements. Leaked
    // element maps would exceed ~250 MiB; the element walk keeps the run well
    // under the cap (struct/enum objects and array shells still leak).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "reclaimed\n"
    );
}

fn struct_enum_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_object_reclaim.tess")
}

fn struct_enum_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_object_reclaim_memory.tess")
}

const STRUCT_ENUM_OBJECT_RECLAIM_OUTPUT: &str = "point 1 2 3\nwrap 4 5 6 7\n\
cell 8\nempty\nloop 0 0 10\nloop 1 1 11\nloop 2 2 12\nbefore 20\nafter 23\n\
enum before 30\nenum after empty\nalias 40 40 42\nconsume 153\n\
consume src 51\nmade 60 61 62\nmade cell 70\narray cell 80\n\
field cell 81 2\noption 90\nresult 91\ndone\n";

#[test]
fn bootstrap_struct_enum_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("struct-enum-object-reclaim");
    let source = struct_enum_object_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the struct/enum object fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap struct/enum object build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap struct/enum object app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STRUCT_ENUM_OBJECT_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_struct_enum_object_reclaim_releases_objects_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("struct-enum-object-reclaim-memory");
    let source = struct_enum_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap struct/enum object memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 2M iterations allocate a 4-field struct and a user-enum object each.
    // Leaked blocks would exceed ~150 MiB; freeing them per iteration keeps
    // the run well under the cap (struct/enum Option/Result bodies still
    // leak by design).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000003000000\n"
    );
}

#[test]
fn bootstrap_std_map_methods_unsupported_types_fail_closed() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-map-methods-bad");
    for (label, source_text) in [
        (
            "key",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<Bool, Int> = Map::new();\n\
             \x20   values.insert(true, 1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "value",
            "import std::map;\n\nfn main() -> Unit {\n\
             \x20   let values: Map<String, Int32> = Map::new();\n\
             \x20   values.insert(\"a\", 1);\n\
             \x20   return;\n\
             }\n",
        ),
    ] {
        let source = dir.join(format!("std_map_methods_bad_{label}.tess"));
        fs::write(&source, source_text).expect("write unsupported map method fixture");
        let output = dir.join(format!("neg-{label}"));
        let result = emit_via(compiler, &["--emit-mir"], &source, &output);
        assert_eq!(
            result.status.code(),
            Some(1),
            "`Map` method unsupported {label} must exit 1:\n{}{}",
            text(&result),
            stderr(&result)
        );
        assert!(
            !output.with_extension("mir").exists(),
            "failed compilation must not leave a partial MIR file"
        );
    }
}

// ---------------------------------------------------------------------------
// M23C thirty-second slice: `std::json`
// ---------------------------------------------------------------------------

fn std_json_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_json.tess")
}

const STD_JSON_OUTPUT: &str = "{\"name\":\"tess\",\"n\":1e2,\"ok\":true,\"items\":[1,2,\"x\"],\"nil\":null}\n\
{\"q\":\"a\\\"b\",\"nl\":\"x\\ny\",\"slash\":\"a/b\",\"u\":\"你好\"}\n\
{\"k\":1,\"k\":2}\n\
[-0,1.0,1e2,2E-3]\n\
true\n\
bad json: unexpected character at byte 7\n\
trail json: trailing characters at byte 5\n";

#[test]
fn bootstrap_std_json_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-json");
    let source = std_json_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the json fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap json build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap json app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STD_JSON_OUTPUT);
}

#[test]
fn bootstrap_std_json_rejects_non_json_arguments() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std-json-bad");
    for (label, source_text) in [
        (
            "parse",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::parse(1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "stringify",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::stringify(1);\n\
             \x20   return;\n\
             }\n",
        ),
        (
            "unknown",
            "import std::json;\n\nfn main() -> Unit {\n\
             \x20   let value = json::lex(\"x\");\n\
             \x20   return;\n\
             }\n",
        ),
    ] {
        let source = dir.join(format!("std_json_bad_{label}.tess"));
        fs::write(&source, source_text).expect("write unsupported json fixture");
        let output = dir.join(format!("neg-{label}"));
        let result = emit_via(compiler, &["--emit-mir"], &source, &output);
        assert_eq!(
            result.status.code(),
            Some(1),
            "`std::json` unsupported {label} must exit 1:\n{}{}",
            text(&result),
            stderr(&result)
        );
        assert!(
            !output.with_extension("mir").exists(),
            "failed compilation must not leave a partial MIR file"
        );
    }
}

// ---------------------------------------------------------------------------
// M23C thirty-third slice: generic `impl` methods
// ---------------------------------------------------------------------------

fn generic_impl_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_methods.tess")
}

const GENERIC_IMPL_METHODS_OUTPUT: &str = "11 hi true\n5 yo false\n4\n42 y\n\
8 r false\n3 w false\n9 m 7\n";

#[test]
fn bootstrap_generic_impl_methods_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-impl-methods");
    let source = generic_impl_methods_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic impl method fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic impl method build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic impl method app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_IMPL_METHODS_OUTPUT);
}

#[test]
fn bootstrap_generic_impl_methods_uninferable_call_fails_closed() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-impl-methods-bad");
    let source = dir.join("generic_impl_methods_bad.tess");
    fs::write(
        &source,
        "struct Holder {\n\
         \x20   var value: Int,\n\
         }\n\n\
         impl Holder {\n\
         \x20   pub fn magic<T>(self: &Self) -> T {\n\
         \x20       panic(\"no value\");\n\
         \x20   }\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let holder = Holder { value: 1 };\n\
         \x20   let value = holder.magic();\n\
         \x20   print(format(\"{}\\n\", value));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write uninferable generic method fixture");
    let output = dir.join("neg");
    let result = emit_via(compiler, &["--emit-mir"], &source, &output);
    assert_eq!(
        result.status.code(),
        Some(1),
        "uninferable generic method must exit 1:\n{}{}",
        text(&result),
        stderr(&result)
    );
    assert!(
        !output.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23C 34th slice: generic structs and impl-level generics
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// M23C 35th slice: trait default methods
// ---------------------------------------------------------------------------

fn trait_default_methods_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_methods.tess")
}

const TRAIT_DEFAULT_METHODS_OUTPUT: &str =
    "hello tess hello tess+hello tess unit 7 unit 7+unit 7 2 9 hello tess unit 7 \n";

#[test]
fn bootstrap_trait_default_methods_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("trait-default-methods");
    let source = trait_default_methods_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the trait default methods fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap trait default methods build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap trait default methods app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), TRAIT_DEFAULT_METHODS_OUTPUT);
}

// ---------------------------------------------------------------------------
// M23C 36th slice: generic trait impls
// ---------------------------------------------------------------------------

fn generic_trait_impl_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_trait_impl.tess")
}

const GENERIC_TRAIT_IMPL_OUTPUT: &str =
    "override box override box! 7 hi 5 9 override box override box \n";

#[test]
fn bootstrap_generic_trait_impl_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-trait-impl");
    let source = generic_trait_impl_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic trait impl fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic trait impl build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic trait impl app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_TRAIT_IMPL_OUTPUT);
}

#[test]
fn bootstrap_generic_trait_impl_uninferable_call_fails_closed() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-trait-impl-bad");
    let source = dir.join("generic_trait_impl_bad.tess");
    fs::write(
        &source,
        "trait Empty<A> {\n\
         \x20   fn make(self: &Self, x: Int) -> A;\n\
         }\n\n\
         struct W<T> {\n\
         \x20   pub v: T,\n\
         }\n\n\
         impl<T, A> Empty<A> for W<T> {\n\
         \x20   fn make(self: &Self, x: Int) -> A {\n\
         \x20       panic(\"none\");\n\
         \x20   }\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let w = W { v: 1 };\n\
         \x20   let value = w.make(1);\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write uninferable generic trait impl fixture");
    let output = dir.join("neg");
    let result = emit_via(compiler, &["--emit-mir"], &source, &output);
    assert_eq!(
        result.status.code(),
        Some(1),
        "uninferable generic trait impl must exit 1:\n{}{}",
        text(&result),
        stderr(&result)
    );
    assert!(
        !output.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

fn generic_struct_impl_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_impl.tess")
}

const GENERIC_STRUCT_IMPL_OUTPUT: &str = "41 5 7 3 hi k 9 k 105 3 4 g\n";

#[test]
fn bootstrap_generic_struct_impl_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-struct-impl");
    let source = generic_struct_impl_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic struct/impl fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic struct/impl build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic struct/impl app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_STRUCT_IMPL_OUTPUT);
}

#[test]
fn bootstrap_impl_level_generic_uninferable_fails_closed() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("impl-level-generic-bad");
    let source = dir.join("impl_level_generic_bad.tess");
    fs::write(
        &source,
        "struct Holder {\n\
         \x20   var value: Int,\n\
         }\n\n\
         impl<T> Holder {\n\
         \x20   fn magic(self: &Self) -> T {\n\
         \x20       panic(\"no value\");\n\
         \x20   }\n\
         }\n\n\
         fn main() -> Unit {\n\
         \x20   let holder = Holder { value: 1 };\n\
         \x20   let value = holder.magic();\n\
         \x20   print(format(\"{}\\n\", value));\n\
         \x20   return;\n\
         }\n",
    )
    .expect("write uninferable impl-level generic fixture");
    let output = dir.join("neg");
    let result = emit_via(compiler, &["--emit-mir"], &source, &output);
    assert_eq!(
        result.status.code(),
        Some(1),
        "uninferable impl-level generic must exit 1:\n{}{}",
        text(&result),
        stderr(&result)
    );
    assert!(
        !output.with_extension("mir").exists(),
        "failed compilation must not leave a partial MIR file"
    );
}

// ---------------------------------------------------------------------------
// M23D seventh slice: Win64 `__chkstk`-style stack probing
// ---------------------------------------------------------------------------

/// Source whose `work` frame exceeds one 4 KiB page, forcing the probe loop.
fn large_frame_source() -> String {
    let mut body = String::from("fn work(seed: Int) -> Int {\n");
    for index in 0..120 {
        body.push_str(&format!("    var v{index}: Int = seed + {index};\n"));
    }
    body.push_str("    return v0 + v119;\n}\n\nfn main() -> Unit {\n");
    body.push_str("    print(format(\"{}\\n\", work(1).to_string()));\n    return;\n}\n");
    body
}

/// `(SizeOfStackReserve, SizeOfStackCommit)` from a PE32+ optional header.
fn pe_stack_fields(bytes: &[u8]) -> (u64, u64) {
    let e_lfanew = u32::from_le_bytes(bytes[0x3c..0x40].try_into().expect("e_lfanew")) as usize;
    assert_eq!(&bytes[e_lfanew..e_lfanew + 4], b"PE\0\0", "PE signature");
    let optional = e_lfanew + 24;
    let magic = u16::from_le_bytes(bytes[optional..optional + 2].try_into().expect("magic"));
    assert_eq!(magic, 0x20b, "expected PE32+");
    let reserve = u64::from_le_bytes(
        bytes[optional + 72..optional + 80]
            .try_into()
            .expect("SizeOfStackReserve"),
    );
    let commit = u64::from_le_bytes(
        bytes[optional + 80..optional + 88]
            .try_into()
            .expect("SizeOfStackCommit"),
    );
    (reserve, commit)
}

#[test]
fn win64_large_frames_emit_stack_probes_and_run_with_default_commit() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("stack-probe");
    let source = dir.join("large_frame.tess");
    fs::write(&source, large_frame_source()).expect("write large-frame source");

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the large-frame fixture"
        );
    }

    let asm = String::from_utf8(read(&dir.join("ref-s.s"), "reference assembly"))
        .expect("assembly is utf-8");
    assert!(
        asm.contains(".Ltess_fn_work_probe:"),
        "large frame must emit the Win64 probe label"
    );
    assert!(
        asm.contains("\ttestq (%rsp, %r11), %r11\n"),
        "large frame must touch each page"
    );
    assert!(
        asm.contains("\tsubq $4096, %r11\n"),
        "probe must advance one page at a time"
    );
    assert!(
        asm.contains("\tjg .Ltess_fn_work_probe\n"),
        "probe must loop until the frame is covered"
    );
    assert!(
        !asm.contains(".Ltess_fn_main_probe:"),
        "small frames must not probe"
    );

    let reference_exe = dir.join("reference.exe");
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command
        .arg("build")
        .arg("-o")
        .arg(&reference_exe)
        .arg(&source)
        .env("PATH", "");
    let reference_build =
        memguard::output_limited(&mut command, memory_cap_mb()).expect("run reference build");
    assert!(
        reference_build.status.success(),
        "reference large-frame build failed:\n{}{}",
        text(&reference_build),
        stderr(&reference_build)
    );
    let reference_run = run_exe(&reference_exe, &dir);
    assert!(
        reference_run.status.success(),
        "reference large-frame app failed: {}",
        stderr(&reference_run)
    );
    assert_eq!(text(&reference_run), "121\n");
    let (reserve, commit) = pe_stack_fields(&read(&reference_exe, "reference EXE"));
    assert_eq!(commit, 0x1000, "stack commit must return to one page");
    assert_eq!(reserve, 0x80_0000, "stack reserve stays 8 MiB");

    let bootstrap_exe = dir.join("bootstrap.exe");
    let bootstrap_build = build_with(compiler, &source, &bootstrap_exe);
    assert!(
        bootstrap_build.status.success(),
        "bootstrap large-frame build failed:\n{}{}",
        text(&bootstrap_build),
        stderr(&bootstrap_build)
    );
    let bootstrap_run = run_exe(&bootstrap_exe, &dir);
    assert!(
        bootstrap_run.status.success(),
        "bootstrap large-frame app failed: {}",
        stderr(&bootstrap_run)
    );
    assert_eq!(text(&bootstrap_run), "121\n");
    let (reserve, commit) = pe_stack_fields(&read(&bootstrap_exe, "bootstrap EXE"));
    assert_eq!(commit, 0x1000, "bootstrap stack commit must be one page");
    assert_eq!(reserve, 0x80_0000, "bootstrap stack reserve stays 8 MiB");
}

// ---------------------------------------------------------------------------
// M23C 37th slice: Map object reclamation
// ---------------------------------------------------------------------------

fn map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_reclaim.tess")
}

fn map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_reclaim_memory.tess")
}

const MAP_RECLAIM_OUTPUT: &str = "made 2 10\nalias 3 30\ninner 4\nouter 4\nfirst 1\n\
second 1 2\npass 4 4\nearly-yes 90\nearly-no 80\nloop 1 0\nloop 1 4\n\
field 10\narray 10\noption 10\ndone\n";

#[test]
fn bootstrap_map_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-reclaim");
    let source = map_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map reclamation fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map reclamation build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map reclamation app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_map_reclaim_releases_objects_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-reclaim-memory");
    let source = map_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map reclamation memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    let mut command = Command::new(&app);
    command.current_dir(&dir);
    let output =
        memguard::output_limited(&mut command, 64).expect("run memory-capped app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        stderr(&output)
    );
    assert_eq!(text(&output), "reclaimed\n");
}

fn option_result_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_object_reclaim.tess")
}

fn option_result_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_object_reclaim_memory.tess")
}

const OPTION_RESULT_OBJECT_RECLAIM_OUTPUT: &str = "some 1\nok 2\nnone\nerr 3\n\
alias 10 11\ntake 12\ntake src 11\narray some 20\narray none\nfield 21 2\n\
before 30\nafter 31\nbranch 40\nbranch keep 42\nparam 2 50\nloop 36\nchain 51\nunwrap 60\n\
is_some true true\nnested 70\nmade 80\njump 90\njump 92\ndone\n";

#[test]
fn bootstrap_option_result_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option-result-object-reclaim");
    let source = option_result_object_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the Option/Result object fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Option/Result object build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap Option/Result object app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), OPTION_RESULT_OBJECT_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_option_result_object_reclaim_releases_objects_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option-result-object-reclaim-memory");
    let source = option_result_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Option/Result object memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M iterations each allocate one Option and two Result objects (16 bytes
    // plus the allocator header). Leaked blocks would exceed ~250 MiB;
    // freeing them per iteration keeps the run well under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 9000000000000\n"
    );
}

fn array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_shell_reclaim.tess")
}

fn array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_shell_reclaim_memory.tess")
}

const ARRAY_SHELL_RECLAIM_OUTPUT: &str = "literal 3 2\nrepeat 4\nalias 10 30\n\
reassign 3\ntake 2\ntake src 6\nfield 9 1\nstrings 2\nstring src s7\njump 2\nmade 3\nborrow 3\nloop 12\ndone\n";

#[test]
fn bootstrap_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-shell-reclaim");
    let source = array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_array_shell_reclaim_releases_shells_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-shell-reclaim-memory");
    let source = array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M iterations each allocate one 16-byte shell and its 32-byte buffer
    // header. Without shell reclamation the leaked blocks exceed 128 MiB;
    // freeing them per iteration keeps the run well under the cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

fn param_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("param_shell_reclaim.tess")
}

fn param_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("param_shell_reclaim_memory.tess")
}

const PARAM_SHELL_RECLAIM_OUTPUT: &str = "total 6\ntake4 11\nidentity 3 1\n\
checked ok 5\nearly err 11\nborrow 3\nonward 12\nnames 2 a1\ndone\n";

#[test]
fn bootstrap_param_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("param-shell-reclaim");
    let source = param_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the parameter shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap parameter shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap parameter shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PARAM_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_param_shell_reclaim_releases_shells_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("param-shell-reclaim-memory");
    let source = param_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap parameter shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M calls each clone eight 16-byte parameter shells. Without parameter
    // shell reclamation the leaked blocks (about 384 MiB) exceed 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 48000000\n"
    );
}

fn iter_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("iter_shell_reclaim.tess")
}

fn iter_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("iter_shell_reclaim_memory.tess")
}

const ITER_SHELL_RECLAIM_OUTPUT: &str = "literal 6\nguard 4\nearly 20 0\n\
repeat 15\nwalk 18\nname a\nname b\npairs 21\ndone\n";

#[test]
fn bootstrap_iter_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("iter-shell-reclaim");
    let source = iter_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the iteration shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap iteration shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap iteration shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ITER_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_iter_shell_reclaim_releases_shells_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("iter-shell-reclaim-memory");
    let source = iter_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap iteration shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M passes each create a four-element array literal shell and buffer.
    // Without iteration shell reclamation the leaked blocks (about 240 MiB)
    // exceed 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 18000012000000\n"
    );
}

fn arg_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arg_shell_reclaim.tess")
}

fn arg_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("arg_shell_reclaim_memory.tess")
}

const ARG_SHELL_RECLAIM_OUTPUT: &str = "direct 3\nparen 2\ngeneric 9\n\
method_generic 2\nimpl_generic 22\nmethod 13\nstatic 2\nnested 2\n\
returned 2 2\nnames 2\ntags 2\ndone\n";

#[test]
fn bootstrap_arg_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("arg-shell-reclaim");
    let source = arg_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the argument shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap argument shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap argument shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARG_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_arg_shell_reclaim_releases_shells_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("arg-shell-reclaim-memory");
    let source = arg_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap argument shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M passes each pass a four-element array literal by value. Without
    // argument shell reclamation the caller's shell and buffer leak (about
    // 240 MiB) and exceed 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

fn nested_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_shell_reclaim.tess")
}

fn nested_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_shell_reclaim_memory.tess")
}

const NESTED_SHELL_RECLAIM_OUTPUT: &str = "literal 2 2 3\nborrow 2 4\n\
mixed 6 7 2\npushed 2 5 10\ncow 2 2 3 1\nslice 2 1 2\nrepeat 3 5 4\n\
words 2 2 c\nmaps 2 11 22\ncalled 2 1 2\nfirst 2 2\niter 10\ndone\n";

#[test]
fn bootstrap_nested_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-shell-reclaim");
    let source = nested_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_nested_shell_reclaim_releases_shells_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-shell-reclaim-memory");
    let source = nested_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M nested literals keep one outer shell/buffer and two inner
    // shells/buffers per iteration without element-shell reclamation (about
    // 576 MiB), which exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 9000006000000\n"
    );
}

fn struct_enum_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_array_shell_reclaim.tess")
}

fn struct_enum_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("struct_enum_array_shell_reclaim_memory.tess")
}

const STRUCT_ENUM_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "field 3 3 7\nborrow 2 5 4\n\
push 3 8 9\nwords 2 b\ngrid 2 2 3\nmixed 11 13 2\nnode 2 15\nempty\noption 2 16\n\
result 1 18\nborrow payload 2 19\nreassign 2 23 2\nalias 24 3 24\ncall 51 4\n\
assign 2 5\ndone\n";

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("struct-enum-array-shell-reclaim");
    let source = struct_enum_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the struct/enum array shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap struct/enum array shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap struct/enum array shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STRUCT_ENUM_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_struct_enum_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("struct-enum-array-shell-reclaim-memory");
    let source = struct_enum_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap struct/enum array shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 3M iterations each keep one struct object, one enum object, two shells
    // and two buffers (about 150 bytes). Without field/payload shell
    // reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 18000012000000\n"
    );
}

fn nested_struct_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_struct_array_shell_reclaim.tess")
}

fn nested_struct_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_struct_array_shell_reclaim_memory.tess")
}

const NESTED_STRUCT_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "ss 3 7 9\nsf 2 5 6\n\
es 9 2 8\nee 2 11\nws 2 b\nmg 11 13\nborrow 13 12\nalias 16 15\nassign 23 2\n\
return 25 1 24\nreassign 32 31\ndone\n";

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-struct-array-shell-reclaim");
    let source = nested_struct_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested struct array shell fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested struct array shell build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested struct array shell app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_STRUCT_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_nested_struct_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-struct-array-shell-reclaim-memory");
    let source = nested_struct_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested struct array shell memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each keep three nested array shells and buffers (about
    // 192 bytes). Without nested shell reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

fn nested_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reclaim.tess")
}

fn nested_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reclaim_memory.tess")
}

const NESTED_OBJECT_RECLAIM_OUTPUT: &str = "unread 3 3\nread 4 5 6\nplain 8 8\n\
option 9 10\nholder 13\nmatch 14 15 16\nwrapper 17 18\nborrow 19 20 21\n\
return 24 25 22\nreassign 28 28\ndeep 31\ndone\n";

#[test]
fn bootstrap_nested_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reclaim");
    let source = nested_object_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested object fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested object build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested object app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_OBJECT_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_nested_object_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reclaim-memory");
    let source = nested_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested object memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each build a 20-field nested struct that is never read.
    // Without nested block reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn deep_nested_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("deep_nested_object_reclaim.tess")
}

fn deep_nested_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("deep_nested_object_reclaim_memory.tess")
}

const DEEP_NESTED_OBJECT_RECLAIM_OUTPUT: &str = "two 4\narrays 9\nenum 7\n\
option\nresult\nread 14 12 15\nmatch 16 17 18\nreturn 19 20\nreassign 30\n\
borrow 31 32 34\nassign 41 40\ndone\n";

#[test]
fn bootstrap_deep_nested_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("deep-nested-object-reclaim");
    let source = deep_nested_object_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the deep nested object fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap deep nested object build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap deep nested object app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DEEP_NESTED_OBJECT_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_deep_nested_object_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("deep-nested-object-reclaim-memory");
    let source = deep_nested_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap deep nested object memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each build a three-level nested graph that is never read.
    // Without deep nested block reclamation the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn nested_object_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reassign.tess")
}

fn nested_object_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_object_reassign_memory.tess")
}

const NESTED_OBJECT_REASSIGN_OUTPUT: &str = "plain 8\narrays 19\nenum 25\n\
option\nresult\nescaped-old 36 34 41\nassign-old 52\nborrow 53 54 60\n\
new-read 67 65 68\nmatch 72 73 74\nloop 30\nouter-loop 25\ndone\n";

#[test]
fn bootstrap_nested_object_reassign_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reassign");
    let source = nested_object_reassign_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested object reassignment fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested object reassignment build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested object reassignment app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_OBJECT_REASSIGN_OUTPUT);
}

#[test]
fn bootstrap_nested_object_reassign_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reassign-memory");
    let source = nested_object_reassign_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested object reassignment memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each reassign a three-level nested graph that is never
    // read. Without nested slot release/re-registration the run exceeds
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn nested_field_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_reassign.tess")
}

fn nested_field_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_reassign_memory.tess")
}

const NESTED_FIELD_REASSIGN_OUTPUT: &str = "basic 4 7 5\narrays 16 3\nenum 23 24\n\
option 28 29\nresult 33 34\nescaped-old 37 35 38\nborrow 44 42 48\n\
deep 53 54 52\nloop 25\nouter-loop 10\nnew-read 61 59 58\npair 71 68 73\ndone\n";

#[test]
fn bootstrap_nested_field_reassign_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reassign");
    let source = nested_field_reassign_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested field reassignment fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field reassignment build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested field reassignment app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_FIELD_REASSIGN_OUTPUT);
}

#[test]
fn bootstrap_nested_field_reassign_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-object-reassign-memory");
    let source = nested_field_reassign_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field reassignment memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each replace a three-level nested graph stored in a
    // struct field. Without field-level slot release/re-registration the run
    // exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn nested_field_path_reassign_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_path_reassign.tess")
}

fn nested_field_path_reassign_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_path_reassign_memory.tess")
}

const NESTED_FIELD_PATH_REASSIGN_OUTPUT: &str = "basic 5 6 4\narrays 12 2 2\n\
deep4 8\npair 71 68\nparent 9 7\nnested-new 80 79 5\noption 23 24\n\
escaped-old 35 36 39\nborrow 42 42 48\ncall 9 10\nborrowed-parent 54 54\n\
outer-loop 4\nloop 25\ncompound 6\ndone\n";

#[test]
fn bootstrap_nested_field_path_reassign_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-path-reassign");
    let source = nested_field_path_reassign_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested field path reassignment fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field path reassignment build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested field path reassignment app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_FIELD_PATH_REASSIGN_OUTPUT);
}

#[test]
fn bootstrap_nested_field_path_reassign_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-path-reassign-memory");
    let source = nested_field_path_reassign_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field path reassignment memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop-scoped iterations each replace a nested path with a fresh
    // constructor and release the tree at scope exit. Without nested-path
    // slot release/re-registration the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 1000000\n");
}

fn nested_field_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_escape.tess")
}

fn nested_field_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_escape_memory.tess")
}

const NESTED_FIELD_ESCAPE_OUTPUT: &str = "read 1 2 8\naddr 21 25 14\n\
return 20 21\nreplace 30 38 34\nscalar 44\noption 50 52\n\
siblings 60 64 61\ncall 70 74 71\nmatch 80 done\ndone\n";

#[test]
fn bootstrap_nested_field_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-escape");
    let source = nested_field_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested field escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested field escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_FIELD_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_nested_field_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-escape-memory");
    let source = nested_field_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop-scoped iterations each read `r.mid.leaf` into an alias and
    // `r.mid.tag` (scalar). Only the aliased leaf leaks; the root, parent and
    // sibling bulk objects must release every pass or the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum 999999000000\n");
}

fn match_payload_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("match_payload_escape.tess")
}

fn match_payload_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("match_payload_escape_memory.tess")
}

const MATCH_PAYLOAD_ESCAPE_OUTPUT: &str = "pair 1 2\noption 5 6\n\
result 7 8\nnested 9 10\nnested-wild\nallwild\nscalar 17\n\
field 20 21 24\npath 26 27 28\nquad 31 32\ncall 90 91\ndone\n";

#[test]
fn bootstrap_match_payload_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("match-payload-escape");
    let source = match_payload_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the match payload escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap match payload escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap match payload escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MATCH_PAYLOAD_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_match_payload_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("match-payload-escape-memory");
    let source = match_payload_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap match payload escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop-scoped iterations each bind only the Leaf payload of a three
    // payload enum; both sibling Bulk payloads and the root must release every
    // pass or the run exceeds 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

fn borrow_root_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("borrow_root_escape.tess")
}

fn borrow_root_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("borrow_root_escape_memory.tess")
}

const BORROW_ROOT_ESCAPE_OUTPUT: &str = "basic 111 222 7228\n\
mut 10 11 32\nfield 41 45 27\nreplace 30 31 38\n\
reassign 40 41 48 55\ndeep 62 63 8\nenum 70 71 11\ndone\n";

#[test]
fn bootstrap_borrow_root_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("borrow-root-escape");
    let source = borrow_root_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the borrow root escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap borrow root escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap borrow root escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), BORROW_ROOT_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_borrow_root_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("borrow-root-escape-memory");
    let source = borrow_root_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap borrow root escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop-scoped iterations construct a large root and borrow it through
    // `&r` to return a tiny leaf alias. The root block must still release
    // every pass; only the borrowed leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-eighth slice: Option/Result payload extraction escape marking
// ---------------------------------------------------------------------------

fn payload_extract_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_escape.tess")
}

fn payload_extract_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_escape_memory.tess")
}

const PAYLOAD_EXTRACT_ESCAPE_OUTPUT: &str = "try-opt 100 101\n\
try-res 110 111\ntry-field 120 121\ntry-res-field 130 131\n\
try-deep 140 141\nunwrap-opt 150 151\nunwrap-field 160 161\n\
unwrap-err 170 171\nunwrap-err-field 180 181\nunwrap-deep 190 191\ndone\n";

#[test]
fn bootstrap_payload_extract_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-escape");
    let source = payload_extract_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload extract escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload extract escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_EXTRACT_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_payload_extract_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-escape-memory");
    let source = payload_extract_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 500k loop iterations each construct a 64-field holder with a tiny Leaf
    // payload and extract it through a field path via `unwrap` / `?`. The
    // holder root and enum block must release every pass; only the extracted
    // leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 249999500000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C fifty-ninth slice: call-argument / method-receiver nested field escape
// ---------------------------------------------------------------------------

fn call_arg_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_escape.tess")
}

fn call_arg_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_escape_memory.tess")
}

const CALL_ARG_ESCAPE_OUTPUT: &str = "fn 3 8\nenum 21 14\nctor 41 27\n\
method 60 62 34\nmarg 182 47 57\nroot 67\nmap 70 73\ndone\n";

#[test]
fn bootstrap_call_arg_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-arg-escape");
    let source = call_arg_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the call arg escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call arg escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap call arg escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CALL_ARG_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_call_arg_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-arg-escape-memory");
    let source = call_arg_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call arg escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and pass `r.mid.leaf` by value. The root and siblings must
    // release every pass; only the passed leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 999999000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixtieth slice: container/aggregate nested object field escape
// ---------------------------------------------------------------------------

fn container_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("container_escape.tess")
}

fn container_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("container_escape_memory.tess")
}

const CONTAINER_ESCAPE_OUTPUT: &str = "array 3 8\nrepeat 21 17\nstruct 41 24\n\
index 61 37\npush 81 47\nset 101 57\nfield 121 68\nmap 70 73\ndone\n";

#[test]
fn bootstrap_container_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("container-escape");
    let source = container_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the container escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap container escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap container escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CONTAINER_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_container_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("container-escape-memory");
    let source = container_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap container escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and store `r.mid.leaf` into a struct literal field and an array
    // literal element. The root and siblings must release every pass; only the
    // stored leaves leak under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1499998500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-first slice: non-replaced nested field write target escape
// ---------------------------------------------------------------------------

fn nested_field_write_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_write_escape.tess")
}

fn nested_field_write_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_field_write_escape_memory.tess")
}

const NESTED_FIELD_WRITE_ESCAPE_OUTPUT: &str = "direct 3 10\nnested 23 47\n\
binding 77 37\ncall 97 44\nfresh 117 56\nmap 60 63\ndone\n";

#[test]
fn bootstrap_nested_field_write_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-write-escape");
    let source = nested_field_write_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested field write escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field write escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested field write escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_FIELD_WRITE_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_nested_field_write_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-field-write-escape-memory");
    let source = nested_field_write_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested field write escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with several sibling Bulk
    // objects and overwrite `r.mid.leaf` with a borrowed field projection. The
    // root, parent and siblings must release every pass; only the overwritten
    // old leaf leaks under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2500004500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-second slice: copy-only field projection escape shortcut
// ---------------------------------------------------------------------------

fn copy_field_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("copy_field_escape.tess")
}

fn copy_field_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("copy_field_escape_memory.tess")
}

const COPY_FIELD_ESCAPE_OUTPUT: &str = "call 5 42 9\nmethod 16 17 16\n\
struct 5 10 17 15\narrays 2 5 5 74\nassign 7 40 7 33\nroot 4 46 84\ndone\n";

#[test]
fn bootstrap_copy_field_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("copy-field-escape");
    let source = copy_field_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the copy field escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap copy field escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap copy field escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), COPY_FIELD_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_copy_field_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("copy-field-escape-memory");
    let source = copy_field_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap copy field escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with String/function-pointer
    // fields and several sibling Bulk objects and pass/store those copy-only
    // field projections. The root and siblings must release every pass under
    // the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000007000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-third slice: Map-carrying field projection snapshot escape
// ---------------------------------------------------------------------------

fn map_field_projection_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_field_projection_escape.tess")
}

fn map_field_projection_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_field_projection_escape_memory.tess")
}

const MAP_FIELD_PROJECTION_ESCAPE_OUTPUT: &str = "direct 2 105 2 2 2\ndirect-sibling 2 1 2 10 2\nreset-before 2\nreset-after 2 400\nnested 2 12\nmaps 2 9\nobject 14 2\nopt 2 10\nchoice 2\ndone\n";

#[test]
fn bootstrap_map_field_projection_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-field-projection-escape");
    let source = map_field_projection_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map field projection escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map field projection escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map field projection escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_FIELD_PROJECTION_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_map_field_projection_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-field-projection-escape-memory");
    let source = map_field_projection_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map field projection escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with shared Map fields and
    // large sibling nested objects and pass `r.m` / `r.inner.m` field
    // projections. Only the aliased Map snapshot references leak; the root
    // block and nested siblings must release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2499999500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-fourth slice: generic call argument escape marking
// ---------------------------------------------------------------------------
fn generic_call_arg_escape_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_call_arg_escape.tess")
}

fn generic_call_arg_escape_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_call_arg_escape_memory.tess")
}

const GENERIC_CALL_ARG_ESCAPE_OUTPUT: &str = "free 3 3 14 10\nassoc 5 6 17 11\nimpl 7 9 20 12\nfield 9 10 16\nmap 2 110\nmethod 3 3296\nreset 2 42 44\ndone\n";

#[test]
fn bootstrap_generic_call_arg_escape_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-call-arg-escape");
    let source = generic_call_arg_escape_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic call argument escape fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic call argument escape build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic call argument escape app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_CALL_ARG_ESCAPE_OUTPUT);
}

#[test]
fn bootstrap_generic_call_arg_escape_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-call-arg-escape-memory");
    let source = generic_call_arg_escape_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic call argument escape memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M loop iterations each construct a Root with a shared Map field and
    // three large nested Leaf siblings and pass `r.m` through a generic free
    // function. The aliased Map snapshot escapes while the root block and
    // sibling nested objects release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000001000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-fifth slice: array field/index projection return copies the shell
// ---------------------------------------------------------------------------
fn array_field_return_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_field_return.tess")
}

fn array_field_return_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_field_return_memory.tess")
}

const ARRAY_FIELD_RETURN_OUTPUT: &str = "arr 3 1 2 3\nparen 2 3 5\nmatrix 2 13 14\ninner 3 47 48 49\nwords 3 one two three\ndone\n";

#[test]
fn bootstrap_array_field_return_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-field-return");
    let source = array_field_return_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array field return fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array field return build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array field return app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_FIELD_RETURN_OUTPUT);
}

#[test]
fn bootstrap_array_field_return_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-field-return-memory");
    let source = array_field_return_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array field return memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 500k loop iterations each construct a loop-local Root with four large
    // nested Leaf siblings and return the `arr` field projection. The returned
    // shell is cloned before the root releases; the root block, nested objects
    // and sibling array shells release every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 250001000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C sixty-sixth slice: Option/Result payload-array extraction return copies
// the shell
// ---------------------------------------------------------------------------
fn array_payload_return_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_payload_return.tess")
}

fn array_payload_return_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_payload_return_memory.tess")
}

const ARRAY_PAYLOAD_RETURN_OUTPUT: &str = "unwrap 3 1 2 3\nok 2 12 13\nerr 3 23 24 25\nparen 2 34 35\nfield 3 45 46 47\nfielderr 3 256 257 258\nnested 2 7 8 10\nwords 3 alpha beta gamma\nsibling 3 69 70 71\ndone\n";

#[test]
fn bootstrap_array_payload_return_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-payload-return");
    let source = array_payload_return_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array payload return fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array payload return build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array payload return app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_PAYLOAD_RETURN_OUTPUT);
}

#[test]
fn bootstrap_array_payload_return_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-payload-return-memory");
    let source = array_payload_return_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array payload return memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 500k loop iterations each construct a loop-local Option<[Int]> and
    // return the payload array through unwrap(). The shell is cloned before
    // the Option releases its payload shell every pass under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 500004000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-seventh slice: direct call/method result array shells are owned
// and released by bindings/temporaries
// ---------------------------------------------------------------------------
fn call_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_array_shell_reclaim.tess")
}

fn call_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_array_shell_reclaim_memory.tess")
}

const CALL_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "call 3 1 2 3\nparen 3 4\nforward 3 7 9\narg 6\nslice 2 20 30\nsplit 3 red blue\nkeys 2 2\nmethod 2 5 6\nunwrap 2 11\nlambda 3 20\nloop 8\niter 33\nreassign 53\ndone\n";

#[test]
fn bootstrap_call_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-array-shell-reclaim");
    let source = call_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the call array shell reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call array shell reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap call array shell reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CALL_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_call_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-array-shell-reclaim-memory");
    let source = call_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call array shell reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1.2M iterations each take over a direct call result shell and a method
    // slice shell; releasing both shells and buffer references keeps the run
    // under the 128 MiB cap (the old call-result boundary leaked about 210 MiB).
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1440007200000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-eighth slice: lambda array parameters clone values and indirect
// function-pointer call results/argument temporaries are reclaimed
// ---------------------------------------------------------------------------
fn indirect_call_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("indirect_call_array_shell_reclaim.tess")
}

fn indirect_call_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("indirect_call_array_shell_reclaim_memory.tess")
}

const INDIRECT_CALL_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "call 3 1 2 3\nparen 3 4\nreassign 3 50\nid 3 7 9\nclone 2 20 3 30\narg 6\niter 33\nparam 3\nafter 2 20\nloop 6\ndone\n";

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("indirect-call-array-shell-reclaim");
    let source = indirect_call_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the indirect call array shell reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap indirect call array shell reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap indirect call array shell reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), INDIRECT_CALL_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_indirect_call_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("indirect-call-array-shell-reclaim-memory");
    let source = indirect_call_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap indirect call array shell reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1.2M iterations each bind an indirect call result, pass a call result to
    // an indirect call, and return an array parameter from a lambda; taking
    // over result shells, releasing argument temporaries and cloning lambda
    // parameters keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2160012600000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C sixty-ninth slice: Option/Result payload extraction and `?` array shell
// ownership is precise
// ---------------------------------------------------------------------------
fn payload_extract_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_array_shell_reclaim.tess")
}

fn payload_extract_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_array_shell_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "user-unwrap 3 5 6 7\nuser-err 2 7 8\nparen 3 5\nreassign 3 5 7\narg 12\niter 6\ntemp-some 3 11 13\ntry-temp 33\ntry-res 12\nlocal 7\nfield 49\ncall 36 45\nmap 8\nwords 2 alpha beta\ndone\n";

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-array-shell-reclaim");
    let source = payload_extract_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload extract array shell reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract array shell reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload extract array shell reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_EXTRACT_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_payload_extract_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-array-shell-reclaim-memory");
    let source = payload_extract_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract array shell reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each bind a user `unwrap` result and a fresh temporary
    // `some([...]).unwrap()` payload of 32-element arrays; taking over the
    // caller-owned shells and releasing them on scope exit keeps the run
    // under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000124000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C seventieth slice: conservative Option/Result payload extraction
// bindings reclaim their cloned array shells
// ---------------------------------------------------------------------------
fn payload_extract_clone_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_clone_shell_reclaim.tess")
}

fn payload_extract_clone_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_clone_shell_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_CLONE_SHELL_RECLAIM_OUTPUT: &str = "user-unwrap 3 5 7\nuser-err 2 8\nlocal 9\nlocal-err 13\ntry-local 19\nfield 27\ncall 73\nparen 35\nreassign 41\nnested 28\nstring 11\nmap 12\nagg 28\ntemp 3 20 22\ndone\n";

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-clone-shell-reclaim");
    let source = payload_extract_clone_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload extract clone shell reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract clone shell reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload extract clone shell reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_EXTRACT_CLONE_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_payload_extract_clone_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-clone-shell-reclaim-memory");
    let source = payload_extract_clone_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract clone shell reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each bind a local `Option`/`Result` unwrap, a field
    // projection unwrap and a local `?` payload of 32-element arrays; releasing
    // the cloned shells on scope exit keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000248000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-first slice: discarded owned array temporaries in expression
// statements reclaim their 16-byte shells and buffer references
// ---------------------------------------------------------------------------
fn discarded_array_shell_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_array_shell_reclaim.tess")
}

fn discarded_array_shell_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_array_shell_reclaim_memory.tess")
}

const DISCARDED_ARRAY_SHELL_RECLAIM_OUTPUT: &str = "literals ok\ncalls 6\nfresh ok\ncomposites ok\nborrow 3 23\nprojection 31 42 7\nlocal 2\nlocal-err 2\ntry 2\nuser 3 11\ndone\n";

#[test]
fn bootstrap_discarded_array_shell_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-array-shell-reclaim");
    let source = discarded_array_shell_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the discarded array shell reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded array shell reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap discarded array shell reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DISCARDED_ARRAY_SHELL_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_discarded_array_shell_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-array-shell-reclaim-memory");
    let source = discarded_array_shell_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded array shell reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each discard a direct call result and an array literal of
    // 32 elements in expression statements; releasing the 16-byte shells and
    // buffer references immediately keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000 32\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-second slice: discarded fresh struct/enum constructor
// temporaries in expression statements release their object blocks, array
// shells, nested trees and Map snapshots
// ---------------------------------------------------------------------------
fn discarded_object_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_object_temp_reclaim.tess")
}

fn discarded_object_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_object_temp_reclaim_memory.tess")
}

const DISCARDED_OBJECT_TEMP_RECLAIM_OUTPUT: &str = "map 7 box 7 8\ndone\n";

#[test]
fn bootstrap_discarded_object_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-object-temp-reclaim");
    let source = discarded_object_temp_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the discarded object temp reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded object temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap discarded object temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DISCARDED_OBJECT_TEMP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_discarded_object_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-object-temp-reclaim-memory");
    let source = discarded_object_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded object temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each discard a fresh struct literal and an enum payload
    // constructor carrying a 32-element array; releasing the blocks, shells
    // and buffer references immediately keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-third slice: discarded fresh object payloads extracted
// from temporary Option/Result constructors in expression statements release
// their payload blocks, array shells, nested trees and Map snapshots
// ---------------------------------------------------------------------------
fn discarded_payload_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_object_reclaim.tess")
}

fn discarded_payload_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_object_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_OBJECT_RECLAIM_OUTPUT: &str = "fresh ok\nnested ok\nmap 7\nlocal 9 51\nkeep 11 12\ntry 13\ndone\n";

#[test]
fn bootstrap_discarded_payload_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-object-reclaim");
    let source = discarded_payload_object_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the discarded payload object reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload object reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap discarded payload object reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DISCARDED_PAYLOAD_OBJECT_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_discarded_payload_object_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-object-reclaim-memory");
    let source = discarded_payload_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload object reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each discard a fresh struct payload extracted from a
    // temporary Option constructor carrying a 32-element array; releasing the
    // payload block, array shell and buffer reference immediately keeps the
    // run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-fourth slice: discarded temporary Option/Result payload
// extractions in expression statements release the outer temporary enum block
// after the payload cleanups
// ---------------------------------------------------------------------------
fn discarded_payload_enum_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_enum_temp_reclaim.tess")
}

fn discarded_payload_enum_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_enum_temp_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_ENUM_TEMP_RECLAIM_OUTPUT: &str =
    "fresh ok\nnested ok\narray 31\nkeep 9 7\ntry ok\nlocal 15 16\ndone\n";

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim");
    let source = discarded_payload_enum_temp_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the discarded payload enum temp reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload enum temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap discarded payload enum temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DISCARDED_PAYLOAD_ENUM_TEMP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_discarded_payload_enum_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-enum-temp-reclaim-memory");
    let source = discarded_payload_enum_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload enum temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 4M iterations each discard two fresh scalar Option payload extractions;
    // releasing the outer 16-byte enum blocks (32-byte allocator blocks) keeps
    // the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C seventy-fifth slice: discarded temporary Option/Result payload
// extractions with Map payloads release the constructor-owned Map reference
// before the outer temporary enum block is freed
// ---------------------------------------------------------------------------
fn discarded_payload_map_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_map_reclaim.tess")
}

fn discarded_payload_map_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("discarded_payload_map_reclaim_memory.tess")
}

const DISCARDED_PAYLOAD_MAP_RECLAIM_OUTPUT: &str =
    "fresh ok\nkeep 7\ntry 4\nlocal 19\ndone\n";

#[test]
fn bootstrap_discarded_payload_map_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-map-reclaim");
    let source = discarded_payload_map_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the discarded payload map reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload map reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap discarded payload map reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DISCARDED_PAYLOAD_MAP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_discarded_payload_map_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("discarded-payload-map-reclaim-memory");
    let source = discarded_payload_map_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap discarded payload map reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each discard a fresh temporary Option<Map> extraction;
    // releasing the Map reference and outer enum block keeps the run under the
    // 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-sixth slice: fresh temporary Option/Result constructor payload
// extractions yielding Map transfer the constructor's single Map reference to
// the binding/assignment/return/aggregate owner without an extra retain
// ---------------------------------------------------------------------------
fn payload_extract_map_binding_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_map_binding_reclaim.tess")
}

fn payload_extract_map_binding_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_extract_map_binding_reclaim_memory.tess")
}

const PAYLOAD_EXTRACT_MAP_BINDING_RECLAIM_OUTPUT: &str =
    "bind 11 20\nfunc 3 4 5\nalias 70 80\nbase 70\nassign 19\nfield 21\nlocal 23\nuser 1\ndone\n";

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-map-binding-reclaim");
    let source = payload_extract_map_binding_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload extract map binding reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract map binding reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload extract map binding reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_EXTRACT_MAP_BINDING_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_payload_extract_map_binding_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-extract-map-binding-reclaim-memory");
    let source = payload_extract_map_binding_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload extract map binding reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations each bind a fresh temporary Option<Map> extraction; taking
    // over the constructor's single reference (no extra retain) and releasing
    // it at scope exit keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-seventh slice: caller-owned temporary Map arguments are released
// after the call returns; borrowed path/field arguments stay owned by bindings
// ---------------------------------------------------------------------------
fn call_arg_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_map_temp_reclaim.tess")
}

fn call_arg_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_arg_map_temp_reclaim_memory.tess")
}

const CALL_ARG_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "new 1\ncall 2\nextract 2 2\nborrow 2 16\nfield 2 17\nreturn 30\nstore 0\nmethod 4 4\ndone\n";

#[test]
fn bootstrap_call_arg_map_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-arg-map-temp-reclaim");
    let source = call_arg_map_temp_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the call arg map temp reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call arg map temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap call arg map temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CALL_ARG_MAP_TEMP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_call_arg_map_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call-arg-map-temp-reclaim-memory");
    let source = call_arg_map_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call arg map temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations pass a fresh Map::new() temporary; releasing it right
    // after the borrowing call returns keeps the run under the 128 MiB cap.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-eighth slice: caller-owned temporary Map method receivers are
// released after the built-in Map method returns; borrowed path/field
// receivers stay owned by bindings
// ---------------------------------------------------------------------------
fn method_receiver_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_receiver_map_temp_reclaim.tess")
}

fn method_receiver_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_receiver_map_temp_reclaim_memory.tess")
}

const METHOD_RECEIVER_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "new 0\ncall 1\nextract 1 1\nget 15\nkeys 1\nmut done\nborrow 1 18\nfield 2 19\nstill 18\ndone\n";

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-receiver-map-temp-reclaim");
    let source = method_receiver_map_temp_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the method receiver map temp reclaim fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method receiver map temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap method receiver map temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), METHOD_RECEIVER_MAP_TEMP_RECLAIM_OUTPUT);
}

#[test]
fn bootstrap_method_receiver_map_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-receiver-map-temp-reclaim-memory");
    let source = method_receiver_map_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method receiver map temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );

    // 1M iterations call `len()` on fresh Map temporaries; releasing each
    // receiver right after the method returns keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C seventy-ninth slice: chained Map payload extraction method receivers
// free the outer temporary Option/Result enum block after the Map payload
// reference is released; borrowed/non-Map receivers stay leak-safe
// ---------------------------------------------------------------------------
fn chained_payload_receiver_enum_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("chained_payload_receiver_enum_reclaim.tess")
}
fn chained_payload_receiver_enum_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("chained_payload_receiver_enum_reclaim_memory.tess")
}
const CHAINED_PAYLOAD_RECEIVER_ENUM_RECLAIM_OUTPUT: &str =
    "len 1\nparen 1\nget 13\nkeys 1\nmut ok\nborrow 1 17\ntry 1 1\ntry ok\nuser 10\nlocal 1 1\nlocal-err 1\ndone\n";
#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim");
    let source = chained_payload_receiver_enum_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the chained payload receiver enum reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap chained payload receiver enum reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap chained payload receiver enum reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CHAINED_PAYLOAD_RECEIVER_ENUM_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_chained_payload_receiver_enum_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("chained-payload-receiver-enum-reclaim-memory");
    let source = chained_payload_receiver_enum_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap chained payload receiver enum reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 4M iterations run two chained payload extraction receivers; freeing each
    // outer enum block after the payload release keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 8000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eightieth slice: user-defined method calls returning Map produce
// caller-owned references; discarded temporaries, built-in Map method
// receivers and call arguments release exactly once; borrowed sources and
// non-fresh Option/Result payload extractions stay leak-safe
// ---------------------------------------------------------------------------
fn method_result_map_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_result_map_temp_reclaim.tess")
}
fn method_result_map_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_result_map_temp_reclaim_memory.tess")
}
const METHOD_RESULT_MAP_TEMP_RECLAIM_OUTPUT: &str =
    "discard\nreceiver 1\narg 1\nlocal 1\npassed 1\nassign 1\nalias 1 1\nopt 1 1\nfield 1\ndone\n";
#[test]
fn bootstrap_method_result_map_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-result-map-temp-reclaim");
    let source = method_result_map_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the method result map temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method result map temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap method result map temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), METHOD_RESULT_MAP_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_method_result_map_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-result-map-temp-reclaim-memory");
    let source = method_result_map_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method result map temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 4M iterations use two method-returned Map receivers and one discarded
    // method result; releasing each caller-owned reference keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 8000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eighty-first slice: fresh temporary Option/Result constructor payload
// extractions outside discarded expression statements release their outer
// temporary enum blocks after the payload word is extracted; discarded
// statements and chained receivers keep their capture paths
// ---------------------------------------------------------------------------
fn binding_payload_enum_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binding_payload_enum_reclaim.tess")
}
fn binding_payload_enum_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binding_payload_enum_reclaim_memory.tess")
}
const BINDING_PAYLOAD_ENUM_RECLAIM_OUTPUT: &str =
    "let 11\ntry 2 3 4\narg 1\nfield 16\nassign 17\nreturn 18\nchain 1\nborrow 21 21\nuser 1\ndone\n";
#[test]
fn bootstrap_binding_payload_enum_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("binding-payload-enum-reclaim");
    let source = binding_payload_enum_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the binding payload enum reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap binding payload enum reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap binding payload enum reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), BINDING_PAYLOAD_ENUM_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_binding_payload_enum_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("binding-payload-enum-reclaim-memory");
    let source = binding_payload_enum_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap binding payload enum reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 4M iterations bind one `unwrap` and one `?` Map payload; releasing the
    // outer temporary enum blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 16000000\n"
    );
}
// ---------------------------------------------------------------------------
// M23C eighty-second slice: read-only scalar-returning built-in array methods
// (`len`/`is_empty`/`contains`) release a caller-owned temporary receiver's
// 16-byte shell and buffer reference once the method returns
// ---------------------------------------------------------------------------
fn array_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_receiver_temp_reclaim.tess")
}
fn array_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_receiver_temp_reclaim_memory.tess")
}
const ARRAY_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal 4 false true false\nnested 2\ncall 3 true 2\nextract 3 true 3\nborrow 3 true 13\ngrid 2 11 22\ndone\n";
#[test]
fn bootstrap_array_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-receiver-temp-reclaim");
    let source = array_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-receiver-temp-reclaim-memory");
    let source = array_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 4M iterations query fresh array literal receivers; releasing the
    // temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 20000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-third slice: mutable and result-returning built-in array methods
// (`push`/`set`/`pop`/`sort`/`slice`) release a caller-owned temporary
// receiver's 16-byte shell and buffer reference once the method returns
// ---------------------------------------------------------------------------
fn array_mut_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_mut_receiver_temp_reclaim.tess")
}
fn array_mut_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_mut_receiver_temp_reclaim_memory.tess")
}
const ARRAY_MUT_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal ok\npop 9\nslice 2 20\ncall 7 2\nrow 1\nextract 2\nvec 5 2 8\nmap 11 11\nborrow 2 9 2 4\ndone\n";
#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-mut-receiver-temp-reclaim");
    let source = array_mut_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array mut receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array mut receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array mut receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_MUT_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_mut_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-mut-receiver-temp-reclaim-memory");
    let source = array_mut_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array mut receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations mutate and slice fresh array literals; releasing the
    // temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 12000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-fourth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a scalar, `String` or function pointer
// ---------------------------------------------------------------------------
fn array_get_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_receiver_temp_reclaim.tess")
}
fn array_get_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "literal 20 true\ncall 7\nextract 4\nstring cde ab x\nvec 5\nborrow 9 7\nnested 2 3 2\nmap 11 11\ndone\n";
#[test]
fn bootstrap_array_get_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-receiver-temp-reclaim");
    let source = array_get_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-receiver-temp-reclaim-memory");
    let source = array_get_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read scalar elements from fresh array literals; releasing
    // the temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-fifth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a plain struct/enum object without `Map`
// leaves (buffer `elem_kind = 0` never walks element objects)
// ---------------------------------------------------------------------------
fn array_get_agg_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_agg_receiver_temp_reclaim.tess")
}
fn array_get_agg_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_agg_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 1 2\ncall 7 8\nextract 1 2\nvec 1 2\nborrow 9 10\nnested 2 3 2\nmap 11\nboxed 11 9\ndone 11 9\n";
#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim");
    let source = array_get_agg_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get agg receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get agg receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get agg receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_agg_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-agg-receiver-temp-reclaim-memory");
    let source = array_get_agg_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get agg receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read plain aggregate elements from fresh array literals;
    // releasing the temporary receiver shells and buffers keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-sixth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is `Map<K, V>`; the hit payload retains the
// extracted map before the receiver buffer drops its element references
// ---------------------------------------------------------------------------
fn array_get_map_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_receiver_temp_reclaim.tess")
}
fn array_get_map_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_MAP_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 11\ncall 22\nextract 11\nvec 22\nnone true\nborrow 11\nkept 22\ndone 11\n";
#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim");
    let source = array_get_map_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get map receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get map receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get map receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_MAP_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_map_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-map-receiver-temp-reclaim-memory");
    let source = array_get_map_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get map receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read `Map` elements from fresh array literals; releasing
    // the temporary receiver shells and buffers keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C eighty-seventh slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is a struct/enum carrying `Map` leaves; the hit
// payload retains its carried maps/array references before the receiver buffer
// releases element leaves
// ---------------------------------------------------------------------------
fn array_get_map_agg_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_agg_receiver_temp_reclaim.tess")
}
fn array_get_map_agg_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_map_agg_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_MAP_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 10 2\ncall 70 8\nextract 30 4\nvec 90 10\nnone true\nborrow 150 16\nenum 170\nnested 2 1\nkept 190 20\n";
#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim");
    let source = array_get_map_agg_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get map agg receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get map agg receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get map agg receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_MAP_AGG_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_map_agg_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-map-agg-receiver-temp-reclaim-memory");
    let source = array_get_map_agg_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get map agg receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read map-carrying struct elements from fresh array
    // literals; releasing the temporary receiver shells, buffers and carried
    // maps keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C eighty-eighth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is itself an array value; the hit payload
// clones its extracted inner shell before the receiver buffer frees element
// shells
// ---------------------------------------------------------------------------
fn array_get_nested_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_nested_receiver_temp_reclaim.tess")
}
fn array_get_nested_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_nested_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_NESTED_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit 2 2\ncall 2 7\nextract 2 10\nvec 2 15\nnone true\nborrow 2 23\nwords 2 c\nkept 2 26\nmaps 1 31\n";
#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim");
    let source = array_get_nested_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get nested receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get nested receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get nested receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_NESTED_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_nested_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-nested-receiver-temp-reclaim-memory");
    let source = array_get_nested_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get nested receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read inner rows from fresh nested array literals; cloning
    // the extracted inner shell and releasing the temporary receiver shells,
    // buffers and element shells keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 15000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C eighty-ninth slice: built-in array `get` releases a caller-owned
// temporary receiver's 16-byte shell and buffer reference once the method
// returns when the element type is the opaque `std::json` handle `Json`
// (`elem_kind = 0`, handles never walked or freed; nodes stay process-lifetime)
// ---------------------------------------------------------------------------
fn array_get_json_receiver_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_json_receiver_temp_reclaim.tess")
}
fn array_get_json_receiver_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_get_json_receiver_temp_reclaim_memory.tess")
}
const ARRAY_GET_JSON_RECEIVER_TEMP_RECLAIM_OUTPUT: &str =
    "lit {\"a\":[1,2],\"b\":\"x\"}\ncall {\"a\":[1,2],\"b\":\"x\"}\nextract {\"a\":[1,2],\"b\":\"x\"}\nvec {\"a\":[1,2],\"b\":\"x\"}\nnone true\nborrow {\"a\":[1,2],\"b\":\"x\"}\nkept {\"a\":[1,2],\"b\":\"x\"}\n";
#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim");
    let source = array_get_json_receiver_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array get JSON receiver temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get JSON receiver temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array get JSON receiver temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_GET_JSON_RECEIVER_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_get_json_receiver_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-get-json-receiver-temp-reclaim-memory");
    let source = array_get_json_receiver_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array get JSON receiver temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations read Json handles from fresh temporary `[Json]` array
    // literals; releasing the receiver shell and buffer (elem_kind = 0, handles
    // never walked/freed) keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\nkept {\"n\":7}\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninetieth slice: nested array element expressions that own a fresh shell
// (direct calls/methods and fresh temporary Option/Result payload extractions)
// transfer that shell into the outer buffer instead of cloning it and leaking
// the original temporary shell/buffer reference; borrowed reads stay cloned
// ---------------------------------------------------------------------------
fn nested_array_element_temp_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_array_element_temp_reclaim.tess")
}
fn nested_array_element_temp_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("nested_array_element_temp_reclaim_memory.tess")
}
const NESTED_ARRAY_ELEMENT_TEMP_RECLAIM_OUTPUT: &str =
    "calls 2 2 2\nmethod 2 20 30\nextract 2 5 8\npush 2 12 9 3\nborrow 1 9 10\nfield 2 31 40\nrepeat 2 50 51\ndone\n";
#[test]
fn bootstrap_nested_array_element_temp_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-array-element-temp-reclaim");
    let source = nested_array_element_temp_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the nested array element temp reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested array element temp reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap nested array element temp reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), NESTED_ARRAY_ELEMENT_TEMP_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_nested_array_element_temp_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("nested-array-element-temp-reclaim-memory");
    let source = nested_array_element_temp_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap nested array element temp reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations build nested array literals from call-result rows;
    // transferring each fresh call-result shell into the outer buffer lets the
    // binding release the outer/inner shells and buffers under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000003000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-first slice: direct Map::new()/map::new() receivers of the
// K/V-independent len() method default their unbound Map<Int, Int> type
// arguments, check without annotation and release the temporary map receiver
// after the call; bound receivers and unannotated bindings keep their rules
// ---------------------------------------------------------------------------
fn map_new_len_infer_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_new_len_infer_reclaim.tess")
}
fn map_new_len_infer_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_new_len_infer_reclaim_memory.tess")
}
const MAP_NEW_LEN_INFER_RECLAIM_OUTPUT: &str =
    "direct 0 0\nparen 0\ntyped 2 1\nafter 0 2\n";
#[test]
fn bootstrap_map_new_len_infer_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-new-len-infer-reclaim");
    let source = map_new_len_infer_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the Map::new().len() inference fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Map::new().len() inference build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap Map::new().len() inference app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_NEW_LEN_INFER_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_map_new_len_infer_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map-new-len-infer-reclaim-memory");
    let source = map_new_len_infer_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap Map::new().len() inference memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations allocate fresh Map<Int, Int> temporaries and call len();
    // releasing each temporary receiver right after the call keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-second slice: same-module functions and methods proven to always
// return a freshly constructed object transfer ownership to the caller, so
// discarded calls release the object block and bindings release it at scope
// exit; alias/borrowed returns keep their leak-safe boundary
// ---------------------------------------------------------------------------
fn fn_object_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_object_return_reclaim.tess")
}
fn fn_object_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_object_return_reclaim_memory.tess")
}
const FN_OBJECT_RETURN_RECLAIM_OUTPUT: &str =
    "discard 2\nbind 3 4\nforward 14 15\nwrap 5 6\nmethod 13 14 23 24\nreceiver 3 4\noption 7\noption_discard 9\nalias 3 4\nlit 30 40\ndone\n";
#[test]
fn bootstrap_fn_object_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fn-object-return-reclaim");
    let source = fn_object_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the function-returned object reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap function-returned object reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap function-returned object reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), FN_OBJECT_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_fn_object_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fn-object-return-reclaim-memory");
    let source = fn_object_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap function-returned object reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations discard a 32-field freshly returned object; releasing the
    // returned block after each discarded call keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-third slice: `?` on a proven-fresh Option/Result operand
// transfers that fresh enum block on the error path, so functions and methods
// containing such `?` are proven fresh and callers reclaim their results;
// non-fresh operands keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn try_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_fresh_return_reclaim.tess")
}
fn try_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_fresh_return_reclaim_memory.tess")
}
const TRY_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "opt 5\nres 10\nfail 5\nforward 9\nmethod 21 22\nchain 31\nalias 1 1\ndone\n";
#[test]
fn bootstrap_try_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("try-fresh-return-reclaim");
    let source = try_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the try fresh-return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap try fresh-return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap try fresh-return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), TRY_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_try_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("try-fresh-return-reclaim-memory");
    let source = try_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap try fresh-return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 2.5M iterations discard four freshly returned Result enum blocks from
    // functions containing a fresh `?` operand; releasing each returned root
    // block keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3124998750000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-fourth slice: fresh temporary Option/Result constructor payload
// extractions yielding an object own the payload block in non-discarded
// contexts and proven-fresh functions/methods returning them transfer
// ownership; borrowed payloads keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn payload_object_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_object_reclaim.tess")
}
fn payload_object_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_object_reclaim_memory.tess")
}
const PAYLOAD_OBJECT_RECLAIM_OUTPUT: &str =
    "bind 1 4\nparen 5\ntry 10 13\nfresh 12 14 25 20 21\nnested 31 33 34\nmap 51\nassign 52 53\nborrow 61 66 60\ndone\n";
#[test]
fn bootstrap_payload_object_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-object-reclaim");
    let source = payload_object_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload object reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload object reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload object reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_OBJECT_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_payload_object_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-object-reclaim-memory");
    let source = payload_object_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload object reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard fresh payload objects carrying a
    // 32-element array; releasing the payload blocks keeps the run under
    // 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 499999500000\n"
    );
}


// ---------------------------------------------------------------------------
// M23C ninety-fifth slice: omitted trait default methods returning freshly
// constructed objects are proven fresh and callers reclaim the returned
// temporary object; alias-returning default methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn trait_default_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_fresh_return_reclaim.tess")
}
fn trait_default_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("trait_default_fresh_return_reclaim_memory.tess")
}
const TRAIT_DEFAULT_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "holder 3 4 3 4 8\nshape 7 8\nresult 9 10\nscaled 12 13\nborrow 80 81\ndone\n";
#[test]
fn bootstrap_trait_default_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("trait-default-fresh-return-reclaim");
    let source = trait_default_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the trait default fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap trait default fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap trait default fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), TRAIT_DEFAULT_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_trait_default_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("trait-default-fresh-return-reclaim-memory");
    let source = trait_default_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap trait default fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard fresh trait default method results
    // carrying a 32-element array; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-sixth slice: generic free functions and method-level generic
// methods returning freshly constructed objects are proven fresh and callers
// reclaim the returned temporary object; alias-returning generic functions
// and methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fresh_return_reclaim.tess")
}
fn generic_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fresh_return_reclaim_memory.tess")
}
const GENERIC_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "discard 2\nbind 3 4\nforward 14 15\nmethod 13 14 24 25\nboxed 8 9\nreceiver 3 4\noption 7\noption_discard 9\nalias 3 4\npassthrough 2 3\ndone\n";
#[test]
fn bootstrap_generic_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-fresh-return-reclaim");
    let source = generic_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-fresh-return-reclaim-memory");
    let source = generic_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard fresh generic function and generic
    // method results carrying a 32-element array; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-seventh slice: impl-level generic block methods returning
// freshly constructed objects are proven fresh and callers reclaim the
// returned temporary object; alias-returning methods and concrete impl
// overrides keep the leak-safe/precedence boundary
// ---------------------------------------------------------------------------
fn generic_impl_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_fresh_return_reclaim.tess")
}
fn generic_impl_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_impl_fresh_return_reclaim_memory.tess")
}
const GENERIC_IMPL_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "box 3 1 4 1 3 7 3 9\npair 9 k k\nshape 1\nopt 1\nconcrete 4 11 3\nalias 3 1\nbool true 1\ndone\n";
#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-impl-fresh-return-reclaim");
    let source = generic_impl_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic impl fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic impl fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic impl fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_IMPL_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_impl_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-impl-fresh-return-reclaim-memory");
    let source = generic_impl_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic impl fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard fresh impl-level generic static and
    // instance method results carrying a 32-element array; releasing the
    // object blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C ninety-eighth/ninety-ninth slices: returning a local fresh binding and
// returning a proven fresh method call on a known non-self receiver join the
// fresh-return fixed point; reassigned/shadowed locals and unproven/unknown
// receivers keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn local_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("local_fresh_return_reclaim.tess")
}
fn local_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("local_fresh_return_reclaim_memory.tess")
}
const LOCAL_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "local 1 2 3 15\nreceiver 16 18 20 13\nsafe 30 30 30 33\nunproven 40 40 40 41\ngeneric 50 52 51\nbump 61 71 61\ndone\n";
#[test]
fn bootstrap_local_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("local-fresh-return-reclaim");
    let source = local_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the local fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap local fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap local fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), LOCAL_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_local_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("local-fresh-return-reclaim-memory");
    let source = local_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap local fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through a local binding or typed receiver; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundredth slice: returning a proven fresh method call on a field
// projection receiver (`self.field`, `local.field`, chained fields) joins the
// fresh-return fixed point; unknown fields, unproven methods and alias returns
// keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn field_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("field_receiver_fresh_return_reclaim.tess")
}
fn field_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("field_receiver_fresh_return_reclaim_memory.tess")
}
const FIELD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "self 30 31 30 32\nfield 33 34 30 35\nchain 40 41 42 43\ngeneric 50 51 50 52\nsafe 60 1 61 3\ndone\n";
#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("field-receiver-fresh-return-reclaim");
    let source = field_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the field receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap field receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap field receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), FIELD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_field_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("field-receiver-fresh-return-reclaim-memory");
    let source = field_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap field receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through field-projection receivers; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-first slice: returning a proven fresh method call on a index_receiver receiver joins the
// fresh-return fixed point; alias returns and unproven methods keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn index_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("index_receiver_fresh_return_reclaim.tess")
}
fn index_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("index_receiver_fresh_return_reclaim_memory.tess")
}
const INDEX_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "index 10 31 10 32\nvalues 31 33 8 34 35 36\nsafe 10 1 20 2\ndone\n";
#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("index_receiver-fresh-return-reclaim");
    let source = index_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the index_receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap index_receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap index_receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), INDEX_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_index_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("index_receiver-fresh-return-reclaim-memory");
    let source = index_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap index_receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through index_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-second slice: returning a proven fresh method call on a call_return_receiver receiver joins the
// fresh-return fixed point; alias returns and unproven methods keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn call_return_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_return_receiver_fresh_return_reclaim.tess")
}
fn call_return_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("call_return_receiver_fresh_return_reclaim_memory.tess")
}
const CALL_RETURN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "call 40 31 30 32\nchain 20 33 41 34 6 35\nsafe 20 1 20 1\ndone\n";
#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim");
    let source = call_return_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the call_return_receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call_return_receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap call_return_receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CALL_RETURN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_call_return_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("call_return_receiver-fresh-return-reclaim-memory");
    let source = call_return_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap call_return_receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through call_return_receiver receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// ---------------------------------------------------------------------------
// M23C hundred-and-third/fourth slices: returning a proven fresh method call
// on a payload_receiver receiver (fresh temporary Option/Result constructor
// payload extraction or known Option/Result receiver type via
// unwrap/unwrap_err) joins the fresh-return fixed point; alias returns and
// unproven methods keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn payload_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_receiver_fresh_return_reclaim.tess")
}
fn payload_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("payload_receiver_fresh_return_reclaim_memory.tess")
}
const PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 2 4 6 8 10 12 14\nknown 16 18 20 23 25 27 29 31 33 35\nsafe 24 19 1 21 10 0\ndone\n";
#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-receiver-fresh-return-reclaim");
    let source = payload_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the payload receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap payload receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_payload_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("payload-receiver-fresh-return-reclaim-memory");
    let source = payload_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap payload receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through payload-extraction receivers; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}
// M23C hundred-and-fifth/sixth slices: returning a proven fresh method call
// on a for-loop variable receiver or a match pattern-binding receiver joins
// the fresh-return fixed point; unknown/conflicting binding types, unproven
// methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn loop_match_binding_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("loop_match_binding_receiver_fresh_return_reclaim.tess")
}
fn loop_match_binding_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("loop_match_binding_receiver_fresh_return_reclaim_memory.tess")
}
const LOOP_MATCH_BINDING_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 9 10\nsafe 1 12 25 0 1 2\ndone\n";
#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("loop-match-binding-receiver-fresh-return-reclaim");
    let source = loop_match_binding_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the loop/match binding receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap loop/match binding receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap loop/match binding receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), LOOP_MATCH_BINDING_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_loop_match_binding_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("loop-match-binding-receiver-fresh-return-reclaim-memory");
    let source = loop_match_binding_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap loop/match binding receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through loop-variable and match pattern-binding receivers; releasing the object blocks
    // keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}

// M23C hundred-and-seventh/eighth slices: proven fresh method calls whose
// receiver is a payload extraction from an Option sugar annotation (`T?`
// normalized to `Option<T>`) or a pattern binding of a declared non-generic
// enum variant constructor call join the fresh-return fixed point;
// unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_sugar_enum_ctor_receiver_fresh_return_reclaim.tess")
}
fn option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory.tess")
}
const OPTION_SUGAR_ENUM_CTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 21 0 1 12 1 14 1 15\ndone\n";
#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option-sugar-enum-ctor-receiver-fresh-return-reclaim");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the option sugar/enum ctor receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap option sugar/enum ctor receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap option sugar/enum ctor receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), OPTION_SUGAR_ENUM_CTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_option_sugar_enum_ctor_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option-sugar-enum-ctor-receiver-fresh-return-reclaim-memory");
    let source = option_sugar_enum_ctor_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap option sugar/enum ctor receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through option sugar and enum variant constructor receivers;
    // releasing the object blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}


// M23C hundred-and-ninth slice: proven fresh method calls whose receiver is a
// `?` payload extraction from a fresh `some(...)`/`ok(...)` constructor, a
// proven fresh function call or a nested `?` join the fresh-return fixed
// point; non-fresh `?` operands, unproven methods and alias returns keep the
// leak-safe boundary
// ---------------------------------------------------------------------------
fn try_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_operator_receiver_fresh_return_reclaim.tess")
}
fn try_operator_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("try_operator_receiver_fresh_return_reclaim_memory.tess")
}
const TRY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 9 4\ndone\n";
#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("try-operator-receiver-fresh-return-reclaim-fresh-return-reclaim");
    let source = try_operator_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the try operator receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap try operator receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap try operator receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), TRY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_try_operator_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("try-operator-receiver-fresh-return-reclaim-fresh-return-reclaim-memory");
    let source = try_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap try operator receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through option sugar and enum variant constructor receivers;
    // releasing the object blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 6000000\n"
    );
}


// M23C hundred-and-tenth slice: proven fresh method calls whose receiver is a
// unary reference expression (`&param`, `&local`, `&field`, `&self.field` and
// chained field borrows) join the fresh-return fixed point; unproven methods
// and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn reference_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("reference_receiver_fresh_return_reclaim.tess")
}
fn reference_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("reference_receiver_fresh_return_reclaim_memory.tess")
}
const REFERENCE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5\nsafe 8 11\ndone\n";
#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("reference-receiver-fresh-return-reclaim-fresh-return-reclaim");
    let source = reference_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the reference receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap reference receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap reference receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), REFERENCE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_reference_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("reference-receiver-fresh-return-reclaim-fresh-return-reclaim-memory");
    let source = reference_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap reference receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through option sugar and enum variant constructor receivers;
    // releasing the object blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 5000000\n"
    );
}

// M23C hundred-and-eleventh slice: proven fresh method calls whose receiver is a declared non-generic enum unit variant path (`Wrap::Empty`, directly, through a `let`-inferred local or an array of unit variants) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn unit_variant_path_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unit_variant_path_receiver_fresh_return_reclaim.tess")
}
fn unit_variant_path_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unit_variant_path_receiver_fresh_return_reclaim_memory.tess")
}
const UNIT_VARIANT_PATH_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4\nsafe 6 4 7 5\ndone\n";
#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = unit_variant_path_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), UNIT_VARIANT_PATH_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_unit_variant_path_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("unit_variant_path_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = unit_variant_path_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap unit_variant_path_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through unit_variant_path_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-twelfth slice: proven fresh method calls whose receiver is a `-> Self` call result, a `Self`-typed parameter or a `Self`-annotated local joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn self_type_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("self_type_receiver_fresh_return_reclaim.tess")
}
fn self_type_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("self_type_receiver_fresh_return_reclaim_memory.tess")
}
const SELF_TYPE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5\nsafe 6 0\ndone\n";
#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = self_type_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the self_type_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap self_type_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap self_type_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), SELF_TYPE_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_self_type_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("self_type_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = self_type_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap self_type_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard wrapper results carrying a 32-element
    // array through self_type_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}

// M23C hundred-and-thirteenth slice: proven fresh method calls whose receiver resolves through generic argument substitution (`Box<Inner>` field/method `-> T` and generic enum `Opt<Inner>` match payload binding) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_receiver_fresh_return_reclaim.tess")
}
fn generic_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_receiver_fresh_return_reclaim_memory.tess")
}
const GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 7\nsafe 7 0\ndone\n";
#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = generic_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-fourteenth slice: proven fresh method calls whose receiver resolves through top-level type aliases (`Held` -> `Inner`, alias chains, alias to array/generic box/Result payload) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn alias_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("alias_receiver_fresh_return_reclaim.tess")
}
fn alias_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("alias_receiver_fresh_return_reclaim_memory.tess")
}
const ALIAS_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 9 10 9\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = alias_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the alias_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap alias_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap alias_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ALIAS_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_alias_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("alias_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = alias_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap alias_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through alias_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-fifteenth slice: proven fresh method calls whose receiver resolves
// through built-in array method results (`get`/`pop` -> `Option<T>`, `slice` -> `[T]`,
// including `std::vec` module-qualified forms) joins the fresh-return fixed
// point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn array_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_method_receiver_fresh_return_reclaim.tess")
}
fn array_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_method_receiver_fresh_return_reclaim_memory.tess")
}
const ARRAY_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 9\nsafe 9 9\ndone\n";
#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-method-receiver-fresh-return-reclaim-fresh-return-reclaim");
    let source = array_method_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array method receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array method receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array method receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array-method-receiver-fresh-return-reclaim-fresh-return-reclaim-memory");
    let source = array_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array method receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    //     // through array_method_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-sixteenth slice: proven fresh method calls whose receiver resolves
// through a declared generic enum variant constructor call (`Opt::Full(x)` -> `Opt<Inner>`,
// including direct `match` scrutinees, `let`-inferred locals and array elements) joins the
// fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_enum_constructor_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_constructor_receiver_fresh_return_reclaim.tess")
}
fn generic_enum_constructor_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_constructor_receiver_fresh_return_reclaim_memory.tess")
}
const GENERIC_ENUM_CONSTRUCTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-enum-constructor-receiver-fresh-return-reclaim-fresh-return-reclaim");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic enum constructor receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic enum constructor receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic enum constructor receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_ENUM_CONSTRUCTOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_enum_constructor_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic-enum-constructor-receiver-fresh-return-reclaim-fresh-return-reclaim-memory");
    let source = generic_enum_constructor_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic enum constructor receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    //     // through generic_enum_constructor_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-seventeenth slice: proven fresh method calls whose receiver resolves
// through method-level generic arguments inferred from call argument receiver types
// (`x.boxed(y)` / `Inner::make_box(y)` -> `Box<Inner>`) joins the fresh-return fixed point;
// unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn method_generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_generic_receiver_fresh_return_reclaim.tess")
}
fn method_generic_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("method_generic_receiver_fresh_return_reclaim_memory.tess")
}
const METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 3 4 7\ndone\n";
#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-generic-receiver-fresh-return-reclaim-fresh-return-reclaim");
    let source = method_generic_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the method generic receiver fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method generic receiver fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap method generic receiver fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_method_generic_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("method-generic-receiver-fresh-return-reclaim-fresh-return-reclaim-memory");
    let source = method_generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap method generic receiver fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    //     // through method_generic_receiver_fresh_return_reclaim receivers; releasing the object
    //     // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-eighteenth slice: proven fresh method calls whose receiver resolves through generic free function return types inferred from argument receiver types (`wrap(x)` -> `Box<Inner>`, `pair_of(a, b)` -> `Pair<Inner, Inner>`) join the fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_fn_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fn_receiver_fresh_return_reclaim.tess")
}
fn generic_fn_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_fn_receiver_fresh_return_reclaim_memory.tess")
}
const GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = generic_fn_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_fn_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic_fn_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_fn_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_fn_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_fn_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_fn_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-nineteenth slice: proven fresh method calls whose receiver resolves through generic struct literal instantiation inferred from field initializer receiver types (`Box { value: x }` -> `Box<Inner>`, skipping concrete fields) join the fresh-return fixed point; compound generic parameters, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_struct_literal_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_literal_receiver_fresh_return_reclaim.tess")
}
fn generic_struct_literal_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_struct_literal_receiver_fresh_return_reclaim_memory.tess")
}
const GENERIC_STRUCT_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_STRUCT_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_struct_literal_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_struct_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_struct_literal_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_struct_literal_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_struct_literal_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twentieth slice: proven fresh method calls whose receiver resolves through static method calls on impl-level generic blocks (`impl<T> Box<T>` `Box::wrap(x)` -> `Box<Inner>`, including `-> Self` returns and multiple impl parameters) join the fresh-return fixed point; instance methods, unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn impl_generic_static_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_static_receiver_fresh_return_reclaim.tess")
}
fn impl_generic_static_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_static_receiver_fresh_return_reclaim_memory.tess")
}
const IMPL_GENERIC_STATIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = impl_generic_static_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), IMPL_GENERIC_STATIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_impl_generic_static_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("impl_generic_static_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = impl_generic_static_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap impl_generic_static_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through impl_generic_static_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-first slice: composite generic parameter patterns (`Box<T>`, `Option<T>`) for generic free functions and method-level generic methods infer their type arguments from argument receiver types (`wrap_boxed(Box { value: x })` -> `Holder<Inner>`) and join the fresh-return fixed point; unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn compound_generic_fn_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_fn_receiver_fresh_return_reclaim.tess")
}
fn compound_generic_fn_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_fn_receiver_fresh_return_reclaim_memory.tess")
}
const COMPOUND_GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), COMPOUND_GENERIC_FN_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_compound_generic_fn_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("compound_generic_fn_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = compound_generic_fn_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap compound_generic_fn_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through compound_generic_fn_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-second slice: composite generic parameter patterns for impl-level generic static methods (`Box<T>`) and generic struct literal fields (`Wrapped<T>` field `Box<T>`) infer their instantiation from argument receiver types and join the fresh-return fixed point; mismatched shapes, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn compound_generic_context_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_context_receiver_fresh_return_reclaim.tess")
}
fn compound_generic_context_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("compound_generic_context_receiver_fresh_return_reclaim_memory.tess")
}
const COMPOUND_GENERIC_CONTEXT_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = compound_generic_context_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), COMPOUND_GENERIC_CONTEXT_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_compound_generic_context_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("compound_generic_context_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = compound_generic_context_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap compound_generic_context_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through compound_generic_context_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}


// M23C hundred-and-twenty-third slice: method-level generic methods declared in impl-level generic blocks infer their method generic arguments from argument receiver types and substitute impl generic arguments from the receiver (`b.boxed(y)` -> `Box<Inner>`, `b.paired(y)` / `Box::make_pair(b, y)` -> `Holder<Inner, Inner>`) and join the fresh-return fixed point; unknown argument types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn impl_generic_method_generic_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_method_generic_receiver_fresh_return_reclaim.tess")
}
fn impl_generic_method_generic_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("impl_generic_method_generic_receiver_fresh_return_reclaim_memory.tess")
}
const IMPL_GENERIC_METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), IMPL_GENERIC_METHOD_GENERIC_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_impl_generic_method_generic_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("impl_generic_method_generic_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = impl_generic_method_generic_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap impl_generic_method_generic_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through impl_generic_method_generic_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-fourth slice: declared generic enum variant constructors with composite generic payload patterns (`Box<T>`, `Option<T>`, `[T]`) infer their instantiation from argument receiver types (`Wrapped::Full(Box { value: x })` -> `Wrapped<Inner>`) and join the fresh-return fixed point; unknown argument types, conflicting/mismatched patterns, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_composite_payload_receiver_fresh_return_reclaim.tess")
}
fn generic_enum_composite_payload_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("generic_enum_composite_payload_receiver_fresh_return_reclaim_memory.tess")
}
const GENERIC_ENUM_COMPOSITE_PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 10 4 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), GENERIC_ENUM_COMPOSITE_PAYLOAD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_generic_enum_composite_payload_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("generic_enum_composite_payload_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = generic_enum_composite_payload_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap generic_enum_composite_payload_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through generic_enum_composite_payload_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-fifth slice: calls through function-pointer parameters, local lambdas and returned function pointers resolve their declared return receiver type (`fn()->Ret`) so proven fresh method calls on their results join the fresh-return fixed point; unknown return types, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn fn_pointer_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_pointer_receiver_fresh_return_reclaim.tess")
}
fn fn_pointer_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fn_pointer_receiver_fresh_return_reclaim_memory.tess")
}
const FN_POINTER_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 2 2 6 8 5 6 7 1\nloop 33\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = fn_pointer_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the fn_pointer_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap fn_pointer_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap fn_pointer_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), FN_POINTER_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_fn_pointer_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fn_pointer_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = fn_pointer_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap fn_pointer_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through fn_pointer_receiver_fresh_return_reclaim receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 3000000\n"
    );
}

// M23C hundred-and-twenty-sixth slice: Map transfer, return and aggregate-storage escape and alias boundaries stay leak-safe (`prefer leaking over dangling`); function/method returned Maps, struct/[Map]/Option<Map> aggregate storage, field aliases/replacements and borrowed-parameter alias returns keep both ends valid and reclaimable paths hold 1M iterations under 128 MiB
// ---------------------------------------------------------------------------
fn map_transfer_alias_boundary_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_transfer_alias_boundary.tess")
}
fn map_transfer_alias_boundary_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_transfer_alias_boundary_memory.tess")
}
const MAP_TRANSFER_ALIAS_BOUNDARY_OUTPUT: &str =
    "return 20 1 60 80 90 8\nagg 14 100 1 1 1\nreplace 200 210\nkeep 300 300\ndone\n";
#[test]
fn bootstrap_map_transfer_alias_boundary_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim");
    let source = map_transfer_alias_boundary_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map_transfer_alias_boundary fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_transfer_alias_boundary fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map_transfer_alias_boundary fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_TRANSFER_ALIAS_BOUNDARY_OUTPUT);
}
#[test]
fn bootstrap_map_transfer_alias_boundary_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_transfer_alias_boundary-fresh-return-reclaim-memory");
    let source = map_transfer_alias_boundary_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_transfer_alias_boundary fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // each iteration uses reclaimable Map transfer/return/aggregate-storage paths
    // through map_transfer_alias_boundary receivers; releasing the object
    // blocks keeps the run under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 4000000\n"
    );
}

// M23C hundred-and-twenty-seventh slice: composite type arguments (`T?` Option sugar, `[T]` arrays and `fn(...) -> T` pointers) inside generic instantiations canonicalize their receiver type spelling (`Box<Inner?>` -> `Box<Option<Inner>>`, `Box<[Inner]>` -> `Box<[Inner]>`) so generic field/method substitution resolves nested receivers and proven fresh method calls join the fresh-return fixed point; unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn composite_generic_arg_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("composite_generic_arg_receiver_fresh_return_reclaim.tess")
}
fn composite_generic_arg_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("composite_generic_arg_receiver_fresh_return_reclaim_memory.tess")
}
const COMPOSITE_GENERIC_ARG_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 2 3 4 5 6 7 8 7\nsafe 3 4\ndone\n";
#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), COMPOSITE_GENERIC_ARG_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_composite_generic_arg_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("composite_generic_arg_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = composite_generic_arg_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap composite_generic_arg_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind two Payload objects carrying 32-element arrays
// through composite_generic_arg_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-twenty-eighth slice: built-in `String` method return types (`len`/predicates/`split`/`chars`/transforms/`parse_int`) feed generic argument inference so proven fresh method calls on `Box::wrap(s.method())` receivers join the fresh-return fixed point; non-string receivers, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn string_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_method_receiver_fresh_return_reclaim.tess")
}
fn string_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_method_receiver_fresh_return_reclaim_memory.tess")
}
const STRING_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 5 1 1 1 3 5 2 2 2 3 42\nunknown 1\ndone\n";
#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = string_method_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the string_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap string_method_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap string_method_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STRING_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_string_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = string_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap string_method_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
// through string_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-twenty-ninth slice: built-in array and `std::vec` scalar/boolean return methods (`len`/`is_empty`/`contains`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; non-array receivers, unproven methods and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn array_scalar_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_scalar_method_receiver_fresh_return_reclaim.tess")
}
fn array_scalar_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("array_scalar_method_receiver_fresh_return_reclaim_memory.tess")
}
const ARRAY_SCALAR_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 3 0 1 3 0\nempty 1\nunknown 1\ndone\n";
#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = array_scalar_method_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), ARRAY_SCALAR_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_array_scalar_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("array_scalar_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = array_scalar_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap array_scalar_method_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
// through array_scalar_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
// under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirtieth slice: built-in `Option`/`Result` boolean predicate methods (`is_some`/`is_none`/`is_ok`/`is_err` -> `Bool`) and primitive scalar `to_string()` methods (`Int`/`Bool`/`Char` -> `String`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn option_result_primitive_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_primitive_method_receiver_fresh_return_reclaim.tess")
}
fn option_result_primitive_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("option_result_primitive_method_receiver_fresh_return_reclaim_memory.tess")
}
const OPTION_RESULT_PRIMITIVE_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 1 1 1 42 true A\nsafe 1\ndone\n";
#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), OPTION_RESULT_PRIMITIVE_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_option_result_primitive_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("option_result_primitive_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = option_result_primitive_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap option_result_primitive_method_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through option_result_primitive_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-first slice: built-in `Map<K, V>` method return types (`get` -> `Option<V>`, `keys` -> `[K]`, `len` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(m.method(...))` receivers join the fresh-return fixed point; non-map receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn map_method_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_method_receiver_fresh_return_reclaim.tess")
}
fn map_method_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_method_receiver_fresh_return_reclaim_memory.tess")
}
const MAP_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 2 2 2 1 3\nsafe 2\ndone\n";
#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = map_method_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map_method_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_method_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map_method_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_METHOD_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_map_method_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_method_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = map_method_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_method_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through map_method_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-second slice: module-qualified `std::string` calls (`byte_slice` -> `String`, `byte_find`/`byte_at` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(string::...(...))` receivers join the fresh-return fixed point; unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn std_string_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_string_call_receiver_fresh_return_reclaim.tess")
}
fn std_string_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("std_string_call_receiver_fresh_return_reclaim_memory.tess")
}
const STD_STRING_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 3 2 97\nsafe 97\ndone\n";
#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = std_string_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the std_string_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap std_string_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap std_string_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), STD_STRING_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_std_string_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("std_string_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = std_string_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap std_string_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through std_string_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-third slice: unary operator receivers (`!` -> `Bool`; `-`/`+`/`~` keep their operand's receiver type) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn unary_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unary_operator_receiver_fresh_return_reclaim.tess")
}
fn unary_operator_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("unary_operator_receiver_fresh_return_reclaim_memory.tess")
}
const UNARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 0 -5 7 -1 -9\nsafe 0\ndone\n";
#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = unary_operator_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the unary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap unary_operator_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap unary_operator_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), UNARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_unary_operator_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("unary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = unary_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap unary_operator_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through unary_operator_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-fourth slice: binary operator receivers (comparisons and logical operators -> `Bool`; arithmetic, bitwise and string concatenation keep the left operand's receiver type, falling back to the right operand) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn binary_operator_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binary_operator_receiver_fresh_return_reclaim.tess")
}
fn binary_operator_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("binary_operator_receiver_fresh_return_reclaim_memory.tess")
}
const BINARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 1 0 1 5 6 6 abcd 4\nsafe 1\ndone\n";
#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = binary_operator_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the binary_operator_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap binary_operator_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap binary_operator_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), BINARY_OPERATOR_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_binary_operator_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("binary_operator_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = binary_operator_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap binary_operator_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through binary_operator_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-fifth slice: cast receivers (`x as T` -> `T`) and literal receivers (`"s"` -> `String`, `'c'` -> `Char`, `true`/`false` -> `Bool`) feed generic argument inference so proven fresh method calls on `Box::wrap(...)` receivers join the fresh-return fixed point; alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn cast_literal_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("cast_literal_receiver_fresh_return_reclaim.tess")
}
fn cast_literal_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("cast_literal_receiver_fresh_return_reclaim_memory.tess")
}
const CAST_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 9 9 6 abc true a\nsafe 1\ndone\n";
#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = cast_literal_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the cast_literal_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap cast_literal_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap cast_literal_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), CAST_LITERAL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_cast_literal_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("cast_literal_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = cast_literal_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap cast_literal_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through cast_literal_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-sixth slice: module-qualified `std::map` call receivers (`map::get` -> `Option<V>`, `map::keys` -> `[K]`, `map::len` -> `Int`) feed generic argument inference so proven fresh method calls on `Box::wrap(map::...)` receivers join the fresh-return fixed point; non-map receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn map_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_call_receiver_fresh_return_reclaim.tess")
}
fn map_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_call_receiver_fresh_return_reclaim_memory.tess")
}
const MAP_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 2 2 2 1 3\nsafe 2\ndone\n";
#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = map_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_map_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = map_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through map_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-thirty-seventh slice: module-qualified `std::path` calls (`join`/`basename`/`dirname` -> `String`, `extension` -> `Option<String>`) and `std::cli` calls (`args` -> `[String]`, `env` -> `Option<String>`) feed generic argument inference so proven fresh method calls on `Box::wrap(path::.../cli::...)` receivers join the fresh-return fixed point; non-string/unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn path_cli_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("path_cli_call_receiver_fresh_return_reclaim.tess")
}
fn path_cli_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("path_cli_call_receiver_fresh_return_reclaim_memory.tess")
}
const PATH_CLI_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 10 c.tess a 3 0 0 0\nsafe 4\ndone\n";
#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = path_cli_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the path_cli_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap path_cli_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap path_cli_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PATH_CLI_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_path_cli_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("path_cli_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = path_cli_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap path_cli_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through path_cli_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-thirty-eighth slice: module-qualified `std::fs` calls (`exists`/`is_dir` -> `Bool`, `read_text`/`list_dir`/`write_text`/`write_bytes`/`copy`/`remove` -> `Result<...,Error>`) and `std::io` calls (`read_line`/`stdin`/`stdout`/`stderr`/`write`/`flush` -> `Result<...,Error>`) feed generic argument inference so proven fresh method calls on `Box::wrap(fs::.../io::...)` receivers join the fresh-return fixed point; non-string/unknown receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn fs_io_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fs_io_call_receiver_fresh_return_reclaim.tess")
}
fn fs_io_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("fs_io_call_receiver_fresh_return_reclaim_memory.tess")
}
const FS_IO_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 0 1 1 1 0\nsafe 0\ndone\n";
#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = fs_io_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the fs_io_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap fs_io_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap fs_io_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), FS_IO_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_fs_io_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("fs_io_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = fs_io_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap fs_io_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through fs_io_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 1000000\n"
    );
}

// M23C hundred-and-139th slice: module-qualified `std::process` calls (Int receivers resolve `process::poll/write/read(...)` and string receivers resolve `run/spawn/stdout_write`) feed generic argument inference so proven fresh method calls on `Box::wrap(process::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn process_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("process_call_receiver_fresh_return_reclaim.tess")
}
fn process_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("process_call_receiver_fresh_return_reclaim_memory.tess")
}
const PROCESS_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 0 0 0 1 0\nsafe 0\ndone\n";
#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = process_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the process_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap process_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap process_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), PROCESS_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_process_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("process_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = process_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap process_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through process_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-140th slice: module-qualified `std::json` calls (string receivers resolve `json::parse(...)` and `Json` receivers resolve `json::stringify(...)`) feed generic argument inference so proven fresh method calls on `Box::wrap(json::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn json_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("json_call_receiver_fresh_return_reclaim.tess")
}
fn json_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("json_call_receiver_fresh_return_reclaim_memory.tess")
}
const JSON_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 1 7 7 5 1\nsafe 1\ndone\n";
#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = json_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the json_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap json_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap json_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), JSON_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_json_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("json_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = json_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap json_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through json_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-141st slice: module-qualified `std::dynlib` calls (string receivers resolve `dynlib::open(...)` and `Module` receivers resolve `close/abi_version/info/has_symbol/last_error`) feed generic argument inference so proven fresh method calls on `Box::wrap(dynlib::...)` receivers join the fresh-return fixed point; non-matching receivers and alias returns keep the leak-safe boundary
// ---------------------------------------------------------------------------
fn dynlib_call_receiver_fresh_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("dynlib_call_receiver_fresh_return_reclaim.tess")
}
fn dynlib_call_receiver_fresh_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("dynlib_call_receiver_fresh_return_reclaim_memory.tess")
}
const DYNLIB_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT: &str =
    "fresh 1 1\nsafe 1\ndone\n";
#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim");
    let source = dynlib_call_receiver_fresh_return_reclaim_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the dynlib_call_receiver_fresh_return_reclaim fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap dynlib_call_receiver_fresh_return_reclaim fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap dynlib_call_receiver_fresh_return_reclaim fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), DYNLIB_CALL_RECEIVER_FRESH_RETURN_RECLAIM_OUTPUT);
}
#[test]
fn bootstrap_dynlib_call_receiver_fresh_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("dynlib_call_receiver_fresh_return_reclaim-fresh-return-reclaim-memory");
    let source = dynlib_call_receiver_fresh_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap dynlib_call_receiver_fresh_return_reclaim fresh return reclaim memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // 1M iterations bind and discard results carrying a 32-element array
    // through dynlib_call_receiver_fresh_return_reclaim receivers; releasing the object blocks keeps the run
    // under 128 MiB.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "sum 2000000\n"
    );
}

// M23C hundred-and-forty-second slice: extended Map transfer/return/aggregate-storage escape and alias boundary fixtures stay leak-safe ("prefer leaking over dangling") on both ends
// ---------------------------------------------------------------------------
fn map_escape_alias_boundary_extended_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("map_escape_alias_boundary_extended.tess")
}
const MAP_ESCAPE_ALIAS_BOUNDARY_EXTENDED_OUTPUT: &str =
    "forward 2 2 3 6 3\nalias 7 10 9\ncarry 42 11 15 13\ndone\n";
#[test]
fn bootstrap_map_escape_alias_boundary_extended_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("map_escape_alias_boundary_extended-fresh-return-reclaim");
    let source = map_escape_alias_boundary_extended_fixture();
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the map_escape_alias_boundary_extended fresh return reclaim fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap map_escape_alias_boundary_extended fresh return reclaim build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap map_escape_alias_boundary_extended fresh return reclaim app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), MAP_ESCAPE_ALIAS_BOUNDARY_EXTENDED_OUTPUT);
}

// v0.6.1: `extern fn` system-library declarations lower to the bare C symbol
// on both compilers, the linker imports the declared symbol from kernel32.dll,
// and calls outside `unsafe` / with unsupported FFI types fail closed.
#[test]
fn bootstrap_extern_system_library_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    // The bootstrap CLI handles only ASCII paths; keep temp outputs inside the
    // repository (the user profile path contains non-ASCII characters).
    let dir = repo_root()
        .join("compiler")
        .join("target")
        .join(format!("tmp-extern-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create extern test dir");
    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join("extern_windows.tess");
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap extern emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference extern emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the extern system library fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap extern build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap extern app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), "true true");

    let outside = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join("err_extern_outside_unsafe.tess");
    let outside_check = Command::new(compiler)
        .arg("check")
        .arg(&outside)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap check");
    assert!(!outside_check.status.success());
    let outside_message = format!("{}{}", text(&outside_check), stderr(&outside_check));
    assert!(
        outside_message.contains("E4008"),
        "missing E4008:\n{outside_message}"
    );

    let bad_type = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join("err_extern_bad_type.tess");
    let bad_check = Command::new(compiler)
        .arg("check")
        .arg(&bad_type)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap check");
    assert!(!bad_check.status.success());
    let bad_message = format!("{}{}", text(&bad_check), stderr(&bad_check));
    assert!(
        bad_message.contains("E9002"),
        "missing E9002:\n{bad_message}"
    );
}

// v0.6.2: `extern "lib" fn ...;` binds a third-party DLL import. Both
// compilers emit identical MIR/assembly, the bootstrap build imports from
// user32.dll alongside the default kernel32.dll, and invalid library names
// fail closed with E9009.
#[test]
fn bootstrap_third_party_extern_library_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = repo_root()
        .join("compiler")
        .join("target")
        .join(format!("tmp-extern-lib-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create third-party extern test dir");
    let source = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join("extern_lib_windows.tess");
    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap third-party extern emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference third-party extern emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the third-party extern fixture"
        );
    }
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap third-party extern build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let bytes = fs::read(&app).expect("read bootstrap third-party exe");
    assert!(
        bytes.windows(b"user32.dll".len()).any(|window| window == b"user32.dll"),
        "bootstrap PE import table does not name user32.dll"
    );
    assert!(
        bytes.windows(b"kernel32.dll".len()).any(|window| window == b"kernel32.dll"),
        "bootstrap PE import table lost kernel32.dll"
    );
    let run = run_exe(&app, &dir);
    assert!(run.status.success(), "bootstrap third-party extern app failed: {}", stderr(&run));
    assert_eq!(text(&run), "true true");

    let bad_library = repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("v06")
        .join("err_extern_bad_library.tess");
    let bad_check = Command::new(compiler)
        .arg("check")
        .arg(&bad_library)
        .env("PATH", "")
        .env("TESS_LINK", env!("CARGO_BIN_EXE_tess-link"))
        .env("TESS_RUNTIME_ARCHIVE", runtime_archive())
        .output()
        .expect("run bootstrap check");
    assert!(!bad_check.status.success());
    let bad_message = format!("{}{}", text(&bad_check), stderr(&bad_check));
    assert!(
        bad_message.contains("E9009"),
        "missing E9009:\n{bad_message}"
    );
}

fn string_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_reclaim.tess")
}

fn string_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_reclaim_memory.tess")
}

fn string_fn_return_reclaim_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_fn_return_reclaim.tess")
}

fn string_fn_return_reclaim_memory_fixture() -> PathBuf {
    repo_root()
        .join("compiler")
        .join("tests")
        .join("fixtures")
        .join("m23c")
        .join("string_fn_return_reclaim_memory.tess")
}

#[test]
fn bootstrap_string_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string-reclaim");
    let source = string_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the string reclamation fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap string reclamation build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap string reclamation app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), "v=012 eq=true\n");
}

#[test]
fn bootstrap_string_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string-reclaim-memory");
    let source = string_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap string reclamation memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    // Without String reclamation the 20,000 rounds retain about 240 MiB
    // (> 128 MiB cap); releasing `out` intermediates keeps the run bounded.
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "2208890\n");
}

#[test]
fn bootstrap_string_fn_return_reclaim_matches_reference_and_runs() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string-fn-return-reclaim");
    let source = string_fn_return_reclaim_fixture();

    for (flag, extension) in [("--emit-mir", "mir"), ("--emit-asm", "s")] {
        let extra = [flag];
        let boot = dir.join(format!("boot-{extension}"));
        let reference = dir.join(format!("ref-{extension}"));
        let boot_result = emit_via(compiler, &extra, &source, &boot);
        assert!(
            boot_result.status.success(),
            "bootstrap emit `{extra:?}` failed:\n{}{}",
            text(&boot_result),
            stderr(&boot_result)
        );
        let reference_result = emit_via(
            Path::new(env!("CARGO_BIN_EXE_tessrc")),
            &extra,
            &source,
            &reference,
        );
        assert!(
            reference_result.status.success(),
            "reference emit `{extra:?}` failed:\n{}{}",
            text(&reference_result),
            stderr(&reference_result)
        );
        assert_eq!(
            read(&boot.with_extension(extension), "bootstrap emission"),
            read(&reference.with_extension(extension), "reference emission"),
            "bootstrap `{extra:?}` differs for the String return reclamation fixture"
        );
    }

    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap String return reclamation build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let run = run_exe(&app, &dir);
    assert!(
        run.status.success(),
        "bootstrap String return reclamation app failed: {}",
        stderr(&run)
    );
    assert_eq!(text(&run), "012345678|ababab|012345678|abab|abab|xy|xy\n");
}

#[test]
fn bootstrap_string_fn_return_reclaim_releases_under_memory_cap() {
    let _guard = serial();
    let compiler = stage1();
    let dir = temp_dir("string-fn-return-reclaim-memory");
    let source = string_fn_return_reclaim_memory_fixture();
    let app = dir.join("app.exe");
    let built = build_with(compiler, &source, &app);
    assert!(
        built.status.success(),
        "bootstrap String return reclamation memory build failed:\n{}{}",
        text(&built),
        stderr(&built)
    );
    let mut command = Command::new(&app);
    let output = memguard::output_limited(&mut command, 128).expect("run limited app");
    assert!(
        output.status.success(),
        "memory-capped run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "202000000\n");
}
