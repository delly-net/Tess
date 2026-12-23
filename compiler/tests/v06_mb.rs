//! v0.6.5: binary compressed `.mir` container (`.mb`).
//!
//! `tessrc build --emit-mb` writes a deterministic, size-reduced `.mb` that is
//! a lossless 1:1 mapping of the `.mir` text (`TMB1` header + LZSS payload).
//! `build <file.mb>` decodes the text back and reuses the `.mir` build path;
//! corrupt containers and unsupported options fail closed with exit code 2 and
//! write no partial artifact. The bootstrap `tessc` mirrors the same encoder,
//! decoder and build path byte-for-byte.

#![cfg(all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::target::TargetSpec;

#[path = "support/memguard.rs"]
mod memguard;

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
        "tess-v06-mb-{label}-{}-{stamp}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn exe_path(dir: &Path, stem: &str) -> PathBuf {
    if cfg!(windows) {
        dir.join(format!("{stem}.exe"))
    } else {
        dir.join(stem)
    }
}

fn output_text(output: &Output) -> (i32, String, String) {
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

fn emit_mir_and_mb(out_dir: &Path) -> (PathBuf, PathBuf) {
    fs::create_dir_all(out_dir).expect("create output dir");
    let output = tessrc()
        .args(["build", "--emit-mir", "--emit-mb", "--no-link", "-o"])
        .arg(out_dir.join("hello"))
        .arg(hello_source())
        .output()
        .expect("run tessrc --emit-mb");
    let (code, _, stderr) = output_text(&output);
    assert_eq!(code, 0, "emit-mb failed: {stderr}");
    (out_dir.join("hello.mir"), out_dir.join("hello.mb"))
}

#[test]
fn emit_mb_is_exact_binary_mir_and_smaller() {
    let dir = temp_dir("emit");
    let (mir_path, mb_path) = emit_mir_and_mb(&dir.join("first"));
    let (mir_path2, mb_path2) = emit_mir_and_mb(&dir.join("second"));
    let mir = fs::read(&mir_path).expect("read hello.mir");
    let mb = fs::read(&mb_path).expect("read hello.mb");
    let mir2 = fs::read(&mir_path2).expect("read second hello.mir");
    let mb2 = fs::read(&mb_path2).expect("read second hello.mb");

    assert_eq!(&mb[0..4], b"TMB1", "expected the `TMB1` magic");
    assert_eq!(mb[4], 1, "expected container version 1");
    assert!(
        mb.len() < mir.len(),
        "expected `.mb` to be smaller than `.mir`: {} >= {}",
        mb.len(),
        mir.len()
    );
    assert_eq!(mb, mb2, "`.mb` output must be deterministic");
    assert_eq!(mir, mir2, "`.mir` output must be deterministic");

    // 1:1 mapping: decode restores the exact `.mir` text bytes, and encoding
    // that text reproduces the exact `.mb` container.
    let decoded = tessrc::mir::binary::decode(&mb).expect("decode .mb");
    assert_eq!(
        decoded.as_bytes(),
        mir.as_slice(),
        "decoded `.mb` must match `.mir` byte for byte"
    );
    let mir_text = std::str::from_utf8(&mir).expect("mir text is UTF-8");
    assert_eq!(
        tessrc::mir::binary::encode(mir_text),
        mb,
        "re-encoding `.mir` must reproduce the `.mb` file"
    );
    let parsed = tessrc::mir::binary::decode_program(&mb).expect("decode + parse");
    assert!(parsed.verify().is_empty(), "decoded MIR must verify");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_mb_compiles_and_runs_like_mir() {
    let dir = temp_dir("build");
    let (_, mb_path) = emit_mir_and_mb(&dir);
    let exe = exe_path(&dir, "from_mb");
    let build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&exe)
        .arg(&mb_path)
        .output()
        .expect("build .mb");
    let (code, _, stderr) = output_text(&build);
    assert_eq!(code, 0, "build .mb failed: {stderr}");
    let run = Command::new(&exe).output().expect("run built exe");
    assert!(run.status.success(), "built exe failed");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, Tess!");

    // `.mb` inputs support the same `--emit-asm`/`--emit-obj`/`--no-link`
    // artifact switches as `.mir` inputs.
    let stem = dir.join("from_mb");
    for flag in ["--emit-asm", "--emit-obj"] {
        let emitted = tessrc()
            .args(["build", flag, "--no-link", "-o"])
            .arg(&stem)
            .arg(&mb_path)
            .output()
            .expect("emit artifact from .mb");
        let (code, _, stderr) = output_text(&emitted);
        assert_eq!(code, 0, "{flag} from .mb failed: {stderr}");
    }
    let ext = TargetSpec::host().object_ext();
    assert!(
        stem.with_extension(ext).is_file(),
        "expected `{}`",
        stem.with_extension(ext).display()
    );
    assert!(
        !fs::read_to_string(stem.with_extension("s"))
            .expect("read asm")
            .trim()
            .is_empty(),
        "expected non-empty assembly"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_mb_and_unsupported_options_fail_closed() {
    let dir = temp_dir("errors");
    let (mir_path, mb_path) = emit_mir_and_mb(&dir);
    let good = fs::read(&mb_path).expect("read hello.mb");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("magic", {
            let mut bytes = good.clone();
            bytes[0] = b'X';
            bytes
        }),
        ("version", {
            let mut bytes = good.clone();
            bytes[4] = 9;
            bytes
        }),
        ("checksum", {
            let mut bytes = good.clone();
            bytes[12] ^= 0xff;
            bytes
        }),
        ("truncated", good[..good.len() - 1].to_vec()),
        ("header", good[..10].to_vec()),
    ];
    for (label, bytes) in cases {
        let bad = dir.join(format!("{label}.mb"));
        fs::write(&bad, bytes).expect("write bad mb");
        let output_path = exe_path(&dir, &format!("out_{label}"));
        let result = tessrc()
            .arg("build")
            .arg("-o")
            .arg(&output_path)
            .arg(&bad)
            .output()
            .expect("build corrupt .mb");
        let (code, _, stderr) = output_text(&result);
        assert_eq!(code, 2, "{label}: corrupt .mb must exit 2: {stderr}");
        assert!(!output_path.exists(), "{label}: no partial artifact");
        assert!(stderr.contains(".mb"), "{label}: unexpected stderr: {stderr}");
    }

    // `.mb` inputs reject the frontend-only / re-emit switches.
    for flag in ["--emit-mir", "--emit-mb", "--debug"] {
        let output_path = exe_path(&dir, "rejected");
        let result = tessrc()
            .arg("build")
            .arg(flag)
            .arg("-o")
            .arg(&output_path)
            .arg(&mb_path)
            .output()
            .expect("build .mb with rejected flag");
        let (code, _, stderr) = output_text(&result);
        assert_eq!(code, 2, "{flag} on .mb must exit 2: {stderr}");
        assert!(stderr.contains("E4020"), "{flag}: {stderr}");
        assert!(!output_path.exists());
    }
    let result = tessrc()
        .arg("build")
        .arg("--no-link")
        .arg("-o")
        .arg(exe_path(&dir, "nolink"))
        .arg(&mb_path)
        .output()
        .expect("build .mb --no-link");
    let (code, _, stderr) = output_text(&result);
    assert_eq!(code, 2, "`--no-link` alone on .mb must exit 2: {stderr}");

    // `.mir` inputs reject `--emit-mb` as well.
    let result = tessrc()
        .arg("build")
        .arg("--emit-mb")
        .arg("--no-link")
        .arg("-o")
        .arg(dir.join("mir_reemit"))
        .arg(&mir_path)
        .output()
        .expect("build .mir with --emit-mb");
    let (code, _, stderr) = output_text(&result);
    assert_eq!(code, 2, "`--emit-mb` on .mir must exit 2: {stderr}");
    assert!(stderr.contains("E4020"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

/// Build `compiler-tess` once per test binary with the reference compiler.
fn bootstrap_compiler(skip: &mut bool) -> Option<&'static Path> {
    static BUILT: OnceLock<Option<PathBuf>> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let cap = memguard::budget_for(1536, "v06_mb bootstrap")?;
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
fn bootstrap_emits_and_compiles_mb_identically() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_emits_and_compiles_mb_identically: memory budget");
        return;
    };
    let dir = temp_dir("parity");
    let ref_dir = dir.join("ref");
    let boot_dir = dir.join("boot");
    fs::create_dir_all(&ref_dir).expect("ref dir");
    fs::create_dir_all(&boot_dir).expect("boot dir");
    let linker = env!("CARGO_BIN_EXE_tess-link");
    let runtime = runtime_dir();

    let ref_out = tessrc()
        .args(["build", "--emit-mir", "--emit-mb", "--no-link", "-o"])
        .arg(ref_dir.join("hello"))
        .arg(hello_source())
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("tessrc emit-mb");
    let (code, _, stderr) = output_text(&ref_out);
    assert_eq!(code, 0, "tessrc emit-mb failed: {stderr}");

    let boot_out = Command::new(compiler)
        .args(["build", "--emit-mir", "--emit-mb", "--no-link", "-o"])
        .arg(boot_dir.join("hello"))
        .arg(hello_source())
        .env("TESS_LINK", linker)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("tessc emit-mb");
    let (code, _, stderr) = output_text(&boot_out);
    assert_eq!(code, 0, "tessc emit-mb failed: {stderr}");

    let ref_mb = fs::read(ref_dir.join("hello.mb")).expect("ref mb");
    let boot_mb = fs::read(boot_dir.join("hello.mb")).expect("boot mb");
    assert_eq!(ref_mb, boot_mb, "tessc and tessrc `.mb` must be byte-identical");
    assert_eq!(
        fs::read(ref_dir.join("hello.mir")).expect("ref mir"),
        fs::read(boot_dir.join("hello.mir")).expect("boot mir"),
        "tessc and tessrc `.mir` must be byte-identical"
    );

    // Both compilers compile the `.mb` input to identical executables.
    let ref_exe = exe_path(&dir, "ref_app");
    let boot_exe = exe_path(&dir, "boot_app");
    let ref_build = tessrc()
        .arg("build")
        .arg("-o")
        .arg(&ref_exe)
        .arg(boot_dir.join("hello.mb"))
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("tessrc build .mb");
    let (code, _, stderr) = output_text(&ref_build);
    assert_eq!(code, 0, "tessrc build .mb failed: {stderr}");
    let boot_build = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&boot_exe)
        .arg(boot_dir.join("hello.mb"))
        .env("TESS_LINK", linker)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("tessc build .mb");
    let (code, _, stderr) = output_text(&boot_build);
    assert_eq!(code, 0, "tessc build .mb failed: {stderr}");
    assert_eq!(
        fs::read(&ref_exe).expect("ref exe"),
        fs::read(&boot_exe).expect("boot exe"),
        "`.mb` executables must be byte-identical across ends"
    );
    let run = Command::new(&boot_exe).output().expect("run boot exe");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, Tess!");

    // The bootstrap rejects corrupt containers with exit code 2, no artifact.
    let mut corrupt = boot_mb.clone();
    corrupt[12] ^= 0xff;
    let bad = dir.join("corrupt.mb");
    fs::write(&bad, corrupt).expect("write corrupt mb");
    let out = exe_path(&dir, "corrupt_out");
    let rejected = Command::new(compiler)
        .arg("build")
        .arg("-o")
        .arg(&out)
        .arg(&bad)
        .env("TESS_LINK", linker)
        .env("TESS_RUNTIME_DIR", &runtime)
        .output()
        .expect("tessc build corrupt .mb");
    let (code, _, stderr) = output_text(&rejected);
    assert_eq!(code, 2, "tessc corrupt .mb must exit 2: {stderr}");
    assert!(stderr.contains("checksum"), "unexpected stderr: {stderr}");
    assert!(!out.exists());
    let _ = fs::remove_dir_all(&dir);
}
