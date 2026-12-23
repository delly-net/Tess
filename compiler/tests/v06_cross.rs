//! v0.6.4 cross-compilation stage A+B tests.
//!
//! The reference compiler (`tessrc`/`tess-link`) and the bootstrap compiler
//! (`tessc`) select the output target from `--target` (default: host) instead
//! of host-only `cfg!` checks. Both x86-64 targets ship with their own runtime
//! and object format, so either host can produce ELF64 (`x86_64-unknown-linux-gnu`)
//! and COFF/PE32+ (`x86_64-pc-windows-msvc`) artifacts.
//!
//! Cross-target binaries are validated structurally (headers, determinism and
//! byte equality between the two compilers); they are not executed here because
//! no emulator is assumed.

#![cfg(all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::archive::{read_archive, read_coff_archive, ArchiveMember};
use tessrc::target::TargetSpec;

#[path = "support/memguard.rs"]
mod memguard;

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn runtime_dir() -> PathBuf {
    repo_root().join("runtime")
}

fn hello_source() -> PathBuf {
    repo_root().join("demo").join("hello").join("hello.tess")
}

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "tess-v06-cross-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// The other supported target (the one a cross build produces on this host).
fn other_target() -> &'static str {
    if TargetSpec::host().is_windows() {
        LINUX
    } else {
        WINDOWS
    }
}

/// Private runtime tree so cross builds write `prebuilt/<triple>/` into the
/// temp directory instead of the repository.
fn copy_runtime_tree(dest: &Path) {
    fn copy_dir(source: &Path, dest: &Path) {
        fs::create_dir_all(dest).expect("create runtime dir");
        for entry in fs::read_dir(source).expect("read runtime dir") {
            let entry = entry.expect("runtime entry");
            let path = entry.path();
            let name = entry.file_name();
            if name == "prebuilt" {
                continue;
            }
            let target = dest.join(name);
            if path.is_dir() {
                copy_dir(&path, &target);
            } else if path.is_file() {
                fs::copy(&path, &target).expect("copy runtime file");
            }
        }
    }
    copy_dir(&runtime_dir(), dest);
}

fn output_text(output: &std::process::Output) -> (i32, String, String) {
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("u16"))
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("u32"))
}

/// Assert an ELF64 x86-64 `ET_EXEC` image.
fn assert_elf64_executable(path: &Path) {
    let bytes = fs::read(path).expect("read ELF image");
    assert!(bytes.len() > 64, "ELF image too small");
    assert_eq!(&bytes[0..4], b"\x7fELF", "missing ELF magic");
    assert_eq!(bytes[4], 2, "expected ELF64 class");
    assert_eq!(bytes[5], 1, "expected little-endian ELF data");
    assert_eq!(read_u16(&bytes, 16), 2, "expected ET_EXEC");
    assert_eq!(read_u16(&bytes, 18), 0x3e, "expected EM_X86_64");
}

/// Assert a PE32+ x86-64 image (MZ/PE signature, machine 0x8664, magic 0x20b).
fn assert_pe32plus(path: &Path) {
    let bytes = fs::read(path).expect("read PE image");
    assert_eq!(&bytes[0..2], b"MZ", "missing DOS header");
    let e_lfanew = read_u32(&bytes, 0x3c) as usize;
    assert_eq!(&bytes[e_lfanew..e_lfanew + 4], b"PE\0\0", "missing PE signature");
    assert_eq!(read_u16(&bytes, e_lfanew + 4), 0x8664, "expected IMAGE_FILE_MACHINE_AMD64");
    let optional = e_lfanew + 24;
    assert_eq!(read_u16(&bytes, optional), 0x20b, "expected PE32+ optional header");
}

#[test]
fn targets_lists_supported_triples_and_host_marker() {
    let (code, stdout, stderr) = output_text(&tessrc().arg("targets").output().expect("run tessrc targets"));
    assert_eq!(code, 0, "targets failed: {stderr}");
    assert!(stdout.contains(LINUX), "{stdout}");
    assert!(stdout.contains(WINDOWS), "{stdout}");
    let host = TargetSpec::host_triple();
    let host_lines: Vec<&str> = stdout.lines().filter(|line| line.contains("[host]")).collect();
    assert_eq!(host_lines.len(), 1, "exactly one host marker: {stdout}");
    assert!(host_lines[0].starts_with(host), "{host} not marked: {stdout}");
}

#[test]
fn unknown_target_fails_closed_for_build_build_runtime_and_link() {
    let dir = temp_dir("unknown-target");
    let out = dir.join("app");
    let build = tessrc()
        .arg("build")
        .arg("--target")
        .arg("aarch64-apple-darwin")
        .arg("-o")
        .arg(&out)
        .arg(hello_source())
        .output()
        .expect("run tessrc build");
    let (code, _, stderr) = output_text(&build);
    assert_eq!(code, 2, "unknown target must exit 2: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    assert!(!out.exists(), "no output may be written on failure");

    let archive = dir.join("bad.a");
    let build_runtime = tessrc()
        .args(["build-runtime", "--target", "aarch64-apple-darwin", "-o"])
        .arg(&archive)
        .output()
        .expect("run tessrc build-runtime");
    let (code, _, stderr) = output_text(&build_runtime);
    assert_eq!(code, 2, "unknown build-runtime target must exit 2: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    assert!(!archive.exists());

    let link = Command::new(env!("CARGO_BIN_EXE_tess-link"))
        .args(["--target", "aarch64-apple-darwin", "-o"])
        .arg(dir.join("linked"))
        .arg(dir.join("missing.o"))
        .output()
        .expect("run tess-link");
    let (code, _, stderr) = output_text(&link);
    assert_eq!(code, 2, "unknown link target must exit 2: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_and_test_reject_cross_target() {
    let cross = other_target();
    let run = tessrc()
        .args(["run", "--target", cross])
        .arg(hello_source())
        .output()
        .expect("run tessrc run");
    let (code, _, stderr) = output_text(&run);
    assert_eq!(code, 2, "cross run must fail closed: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    assert!(stderr.contains("cannot execute a cross-target binary"), "{stderr}");

    let dir = temp_dir("cross-test");
    let test = tessrc()
        .args(["test", "--target", cross])
        .arg(hello_source())
        .env("TESS_RUNTIME_DIR", cross_runtime_tree(&dir))
        .output()
        .expect("run tessrc test");
    let (code, _, stderr) = output_text(&test);
    assert_eq!(code, 2, "cross test must fail closed: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

fn cross_runtime_tree(dir: &Path) -> PathBuf {
    let runtime = dir.join("runtime");
    copy_runtime_tree(&runtime);
    runtime
}

#[test]
fn cross_emit_obj_and_asm_are_deterministic_and_well_formed() {
    let cross = other_target();
    let dir = temp_dir("emit");
    let runtime = cross_runtime_tree(&dir);
    let first = dir.join("first");
    let second = dir.join("second");
    fs::create_dir_all(&first).expect("first dir");
    fs::create_dir_all(&second).expect("second dir");
    for out_dir in [&first, &second] {
        let output = tessrc()
            .args(["build", "--target", cross, "--emit-obj", "--no-link", "-o"])
            .arg(out_dir.join("hello.exe"))
            .arg(hello_source())
            .env("TESS_RUNTIME_DIR", &runtime)
            .output()
            .expect("run tessrc cross emit-obj");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "cross emit-obj failed: {stderr}");
        let output = tessrc()
            .args(["build", "--target", cross, "--emit-asm", "--no-link", "-o"])
            .arg(out_dir.join("hello.exe"))
            .arg(hello_source())
            .env("TESS_RUNTIME_DIR", &runtime)
            .output()
            .expect("run tessrc cross emit-asm");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "cross emit-asm failed: {stderr}");
    }
    let ext = if cross == LINUX { "o" } else { "obj" };
    let a = fs::read(first.join(format!("hello.{ext}"))).expect("first object");
    let b = fs::read(second.join(format!("hello.{ext}"))).expect("second object");
    assert_eq!(a, b, "cross object must be deterministic");
    let asm_a = fs::read_to_string(first.join("hello.s")).expect("first asm");
    let asm_b = fs::read_to_string(second.join("hello.s")).expect("second asm");
    assert_eq!(asm_a, asm_b, "cross assembly must be deterministic");
    assert!(!asm_a.trim().is_empty());

    if cross == LINUX {
        assert_eq!(&a[0..4], b"\x7fELF", "expected ELF64 relocatable object");
        assert_eq!(read_u16(&a, 16), 1, "expected ET_REL");
        assert_eq!(read_u16(&a, 18), 0x3e, "expected EM_X86_64");
    } else {
        let machine = read_u16(&a, 0);
        assert_eq!(machine, 0x8664, "expected COFF x64 machine");
        let sections = read_u16(&a, 2);
        assert!(sections >= 1, "COFF object must have sections");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cross_build_runtime_and_link_produce_a_well_formed_image() {
    let cross = other_target();
    let dir = temp_dir("link");
    let runtime = cross_runtime_tree(&dir);
    let archive_a = dir.join("first-runtime");
    let archive_b = dir.join("second-runtime");
    for archive in [&archive_a, &archive_b] {
        let output = tessrc()
            .args(["build-runtime", "--target", cross, "-o"])
            .arg(archive)
            .env("TESS_RUNTIME_DIR", &runtime)
            .output()
            .expect("run tessrc build-runtime");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "cross build-runtime failed: {stderr}");
    }
    let a = fs::read(&archive_a).expect("first archive");
    let b = fs::read(&archive_b).expect("second archive");
    assert_eq!(a, b, "cross runtime archive must be deterministic");
    let members: Vec<ArchiveMember> = if cross == LINUX {
        read_archive(&a).expect("parse GNU archive")
    } else {
        read_coff_archive(&a).expect("parse COFF archive")
    };
    let names: Vec<String> = members.iter().map(|member| member.name.clone()).collect();
    let ext = if cross == LINUX { "o" } else { "obj" };
    for stem in ["mem", "start", "shim", "ffi_guard", "plugin_os"] {
        let expected = format!("{stem}.{ext}");
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }

    let first = dir.join(if cross == WINDOWS { "hello.exe" } else { "hello" });
    let second = dir.join(if cross == WINDOWS { "hello2.exe" } else { "hello2" });
    for output_path in [&first, &second] {
        let output = tessrc()
            .args(["build", "--target", cross, "-o"])
            .arg(output_path)
            .arg(hello_source())
            .env("TESS_RUNTIME_DIR", &runtime)
            .output()
            .expect("run tessrc cross build");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "cross build failed: {stderr}");
    }
    let image_a = fs::read(&first).expect("first image");
    let image_b = fs::read(&second).expect("second image");
    assert_eq!(image_a, image_b, "cross executable must be deterministic");
    if cross == LINUX {
        assert_elf64_executable(&first);
    } else {
        assert_pe32plus(&first);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mir_input_builds_for_its_declared_cross_target() {
    let cross = other_target();
    let dir = temp_dir("mir");
    let runtime = cross_runtime_tree(&dir);
    let mir_file = dir.join("hello.mir");
    let emitted = tessrc()
        .args(["build", "--target", cross, "--emit-mir", "--no-link", "-o"])
        .arg(dir.join("hello"))
        .arg(hello_source())
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("run tessrc cross emit-mir");
    let (code, _, stderr) = output_text(&emitted);
    assert_eq!(code, 0, "emit-mir failed: {stderr}");
    let mir_text = fs::read_to_string(&mir_file).expect("read emitted mir");
    assert!(
        mir_text.starts_with(&format!(".mir mir-v1\n.target {cross}\n")),
        "unexpected MIR header: {}",
        &mir_text[..mir_text.len().min(80)]
    );

    let ext = if cross == LINUX { "o" } else { "obj" };
    let from_mir = tessrc()
        .args(["build", "--target", cross, "--emit-obj", "--no-link", "-o"])
        .arg(dir.join("from-mir.exe"))
        .arg(&mir_file)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("run tessrc mir emit-obj");
    let (code, _, stderr) = output_text(&from_mir);
    assert_eq!(code, 0, "mir emit-obj failed: {stderr}");
    let mir_obj = fs::read(dir.join(format!("from-mir.{ext}"))).expect("mir object");
    // Objects embed the source file name, so compare the `.mir` build against
    // itself for determinism and check the target container format.
    let again = tessrc()
        .args(["build", "--target", cross, "--emit-obj", "--no-link", "-o"])
        .arg(dir.join("from-mir2.exe"))
        .arg(&mir_file)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("run tessrc mir emit-obj again");
    let (code, _, stderr) = output_text(&again);
    assert_eq!(code, 0, "mir emit-obj failed: {stderr}");
    let mir_obj2 = fs::read(dir.join(format!("from-mir2.{ext}"))).expect("mir object 2");
    assert_eq!(mir_obj, mir_obj2, ".mir object must be deterministic");
    if cross == LINUX {
        assert_eq!(&mir_obj[0..4], b"\x7fELF", "expected ELF64 object");
        assert_eq!(read_u16(&mir_obj, 18), 0x3e, "expected EM_X86_64");
    } else {
        assert_eq!(read_u16(&mir_obj, 0), 0x8664, "expected COFF x64 machine");
    }

    // Without `--target` the `.mir` target must match the host and fails closed.
    let host_build = tessrc()
        .args(["build", "--emit-obj", "--no-link", "-o"])
        .arg(dir.join("host.exe"))
        .arg(&mir_file)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("run tessrc host mir build");
    let (code, _, stderr) = output_text(&host_build);
    assert_eq!(code, 2, "cross .mir without --target must fail: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

/// Build `compiler-tess` once per test binary with the reference compiler.
fn bootstrap_compiler(skip: &mut bool) -> Option<&'static Path> {
    static BUILT: OnceLock<Option<PathBuf>> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let cap = memguard::budget_for(1536, "v06_cross bootstrap")?;
        let dir = temp_dir("bootstrap");
        let output = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
        let entry = repo_root()
            .join("compiler-tess")
            .join("src")
            .join("90_main.tess");
        let mut command = tessrc();
        command.arg("build").arg("-o").arg(&output).arg(&entry);
        command.env("TESS_RUNTIME_DIR", runtime_dir());
        let result = memguard::output_limited(&mut command, cap).expect("run tessrc build");
        assert!(
            result.status.success(),
            "bootstrap build failed:\n{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        Some(output)
    });
    if built.is_none() {
        *skip = true;
    }
    built.as_deref()
}

#[test]
fn bootstrap_cross_matches_reference_and_targets_listing() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_cross_matches_reference_and_targets_listing: memory budget");
        return;
    };
    let cross = other_target();
    let dir = temp_dir("bootstrap-cross");
    let runtime = cross_runtime_tree(&dir);
    let linker = env!("CARGO_BIN_EXE_tess-link");

    // Targets listing parity.
    let ref_targets = output_text(&tessrc().arg("targets").output().expect("tessrc targets"));
    let boot_targets = output_text(
        &Command::new(compiler)
            .arg("targets")
            .output()
            .expect("tessc targets"),
    );
    assert_eq!(boot_targets.0, 0, "{}", boot_targets.2);
    assert_eq!(boot_targets.1, ref_targets.1, "targets listings must match");

    // Cross object parity: tessc and tessrc produce identical bytes.
    let ext = if cross == LINUX { "o" } else { "obj" };
    for (label, compiler_path) in [("tessrc", None), ("tessc", Some(compiler))] {
        let mut command = match compiler_path {
            Some(path) => Command::new(path),
            None => tessrc(),
        };
        command
            .args(["build", "--target", cross, "--emit-obj", "--no-link", "-o"])
            .arg(dir.join(format!("{label}.exe")))
            .arg(hello_source())
            .env("TESS_RUNTIME_DIR", &runtime)
            .env("TESS_LINK", linker);
        let output = command.output().expect("run cross emit-obj");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "{label} cross emit failed: {stderr}");
    }
    let ref_obj = fs::read(dir.join(format!("tessrc.{ext}"))).expect("tessrc object");
    let boot_obj = fs::read(dir.join(format!("tessc.{ext}"))).expect("tessc object");
    assert_eq!(ref_obj, boot_obj, "cross objects must be byte-identical across ends");

    // Self-hosted build-runtime for the cross target is deterministic and complete.
    let rt_a = dir.join("rt-a");
    let rt_b = dir.join("rt-b");
    for archive in [&rt_a, &rt_b] {
        let output = Command::new(compiler)
            .args(["build-runtime", "--target", cross, "-o"])
            .arg(archive)
            .env("TESS_RUNTIME_DIR", &runtime)
            .env("TESS_LINK", linker)
            .output()
            .expect("run tessc build-runtime");
        let (code, _, stderr) = output_text(&output);
        assert_eq!(code, 0, "tessc cross build-runtime failed: {stderr}");
    }
    let a = fs::read(&rt_a).expect("tessc runtime a");
    let b = fs::read(&rt_b).expect("tessc runtime b");
    assert_eq!(a, b, "tessc cross runtime archive must be deterministic");
    let members: Vec<ArchiveMember> = if cross == LINUX {
        read_archive(&a).expect("parse GNU archive")
    } else {
        read_coff_archive(&a).expect("parse COFF archive")
    };
    let names: Vec<String> = members.iter().map(|member| member.name.clone()).collect();
    for stem in ["mem", "start", "shim", "ffi_guard", "plugin_os"] {
        let expected = format!("{stem}.{ext}");
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }

    // Publish the self-hosted archive for the cross target and link with both
    // compilers; both executables must be byte-identical.
    let archive_name = if cross == WINDOWS { "tessrt.lib" } else { "libtessrt.a" };
    let prebuilt = runtime.join("prebuilt").join(cross).join(archive_name);
    fs::create_dir_all(prebuilt.parent().expect("prebuilt parent")).expect("create prebuilt");
    fs::copy(&rt_a, &prebuilt).expect("install prebuilt archive");
    let ref_exe = dir.join(if cross == WINDOWS { "ref.exe" } else { "ref" });
    let boot_exe = dir.join(if cross == WINDOWS { "boot.exe" } else { "boot" });
    for (label, command) in [
        (
            "tessrc",
            tessrc()
                .args(["build", "--target", cross, "-o"])
                .arg(&ref_exe)
                .arg(hello_source())
                .env("TESS_RUNTIME_DIR", &runtime)
                .output(),
        ),
        (
            "tessc",
            Command::new(compiler)
                .args(["build", "--target", cross, "-o"])
                .arg(&boot_exe)
                .arg(hello_source())
                .env("TESS_RUNTIME_DIR", &runtime)
                .env("TESS_LINK", linker)
                .output(),
        ),
    ] {
        let (code, _, stderr) = output_text(&command.expect("run cross link"));
        assert_eq!(code, 0, "{label} cross link failed: {stderr}");
    }
    let ref_image = fs::read(&ref_exe).expect("tessrc cross image");
    let boot_image = fs::read(&boot_exe).expect("tessc cross image");
    assert_eq!(ref_image, boot_image, "cross executables must be byte-identical across ends");
    if cross == LINUX {
        assert_elf64_executable(&ref_exe);
    } else {
        assert_pe32plus(&ref_exe);
    }
    let _ = fs::remove_dir_all(&dir);
}
