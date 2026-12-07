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
        let mut runtime = Command::new(env!("CARGO_BIN_EXE_tessc"));
        runtime.arg("build-runtime").env("PATH", "");
        let runtime = memguard::output_limited(&mut runtime, memory_cap_mb())
            .expect("run tessc build-runtime");
        assert!(
            runtime.status.success(),
            "runtime build failed:\n{}{}",
            String::from_utf8_lossy(&runtime.stdout),
            String::from_utf8_lossy(&runtime.stderr)
        );
        assert!(runtime_archive().is_file(), "tessrt.lib missing");

        let dir = temp_dir("stage1");
        let output = dir.join("tess.exe");
        let mut command = Command::new(env!("CARGO_BIN_EXE_tessc"));
        command
            .arg("build")
            .arg("-o")
            .arg(&output)
            .arg(entry_point())
            .env("PATH", "");
        let result = memguard::output_limited(&mut command, memory_cap_mb())
            .expect("run tessc build");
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

/// `abi_mkdir` shells out to `cmd`, which needs a non-empty `PATH`. The test
/// pre-creates every output directory so the empty-`PATH` build never leaves
/// the compiler and cannot fall back to an external assembler or linker.
fn precreate_plugin_dirs(project: &Path) {
    fs::create_dir_all(
        project
            .join("dist")
            .join("math")
            .join("x86_64-pc-windows-msvc"),
    )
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessc"));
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
    const MATH_DLL: &str = "109, 97, 116, 104, 46, 100, 108, 108";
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
        .join("dist")
        .join("math")
        .join("x86_64-pc-windows-msvc")
        .join("math.dll")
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
