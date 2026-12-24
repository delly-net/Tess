//! v0.6.6 integration tests: plugin `.tlb` Tess Library packaging.
//!
//! Plugins compile to `.mb` first and are packed into a deterministic STORE
//! zip `.tlb`. Final compilation:
//! - single-file (static) builds unpack every packaged `.tess` source and
//!   compile them together with the host;
//! - multi-file (dynamic) builds turn the archive's `.mb` into `.dll`/`.so`
//!   and the host loads it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::tlb;

#[path = "support/memguard.rs"]
mod memguard;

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
        std::env::temp_dir().join(format!("tess-v066-tlb-{label}-{}-{stamp}", std::process::id()));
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

fn native_backend_available() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join("tess.toml")
}

fn tlb_of(dir: &Path) -> PathBuf {
    dir.join("dist").join("math").join("math.tlb")
}

/// v0.6.10: default dynamic plugin library next to the main program.
fn plugin_lib(dir: &Path) -> PathBuf {
    dir.join("host")
        .join("src")
        .join(format!("math.0.3.0.{}", if cfg!(windows) { "dll" } else { "so" }))
}

fn set_mode(dir: &Path, mode: &str) {
    let manifest = fs::read_to_string(manifest_path(dir))
        .expect("manifest")
        .replace(
            "plugin-mode = \"dynamic\"",
            &format!("plugin-mode = \"{mode}\""),
        );
    fs::write(manifest_path(dir), manifest).expect("write manifest");
}

/// Rewrite `[plugins.math]` so the plugin is referenced only by its `.tlb`.
fn use_tlb_only(dir: &Path) {
    let manifest = fs::read_to_string(manifest_path(dir)).expect("manifest");
    let replaced = manifest
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("source =") || line.trim_start().starts_with("abi =") {
                String::new()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let replaced = replaced.replacen(
        "[plugins.math]",
        "[plugins.math]\ntlb = \"dist/math/math.tlb\"",
        1,
    );
    fs::write(manifest_path(dir), replaced).expect("write manifest");
    let _ = fs::remove_dir_all(dir.join("math"));
    fs::remove_file(dir.join("math.tessabi.json")).ok();
}

#[test]
fn multi_file_sources_are_packaged_with_references() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("multi-src");
    fs::write(
        dir.join("math").join("src").join("helper.tess"),
        "pub fn zero() -> Int {\n    return 0;\n}\n",
    )
    .expect("write helper");
    let math_path = dir.join("math").join("src").join("math.tess");
    let math = fs::read_to_string(&math_path).expect("read math");
    fs::write(
        &math_path,
        format!("import \"helper.tess\" as helper;\n{math}")
            .replace("return a + b;", "return a + b + helper::zero();"),
    )
    .expect("write math");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "multi-source build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let archive = tlb::unpack_tlb(&fs::read(tlb_of(&dir)).expect("read tlb")).expect("unpack");
    assert!(
        archive.entry("src/math.tess").is_some(),
        "entry source missing"
    );
    assert!(
        archive.entry("src/helper.tess").is_some(),
        "imported source missing: {:?}",
        archive.meta.files
    );
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert!(run.status.success(), "run failed");
    assert!(text(&run).contains("3\n"), "stdout: {}", text(&run));
}

#[test]
fn dynamic_build_emits_deterministic_tlb_archive() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("archive");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        build.status.success(),
        "dynamic build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let tlb_path = tlb_of(&dir);
    assert!(tlb_path.is_file(), "tlb archive missing at {}", tlb_path.display());
    let first = fs::read(&tlb_path).expect("read tlb");
    let archive = tlb::unpack_tlb(&first).expect("valid tlb");
    assert_eq!(archive.meta.alias, "math");
    assert_eq!(archive.meta.entry, "src/math.tess");
    assert!(archive.entry("plugin.mb").is_some(), "plugin.mb missing");
    assert!(
        archive.entry("math.tessabi.json").is_some(),
        "contract missing"
    );
    assert!(archive.entry("math.h").is_some(), "header missing");
    assert!(
        archive.entry("src/math.tess").is_some(),
        "entry source missing"
    );
    assert!(
        archive.meta.files.contains(&"src/math.tess".to_string()),
        "files list incomplete: {:?}",
        archive.meta.files
    );
    let stdout = text(&build);
    assert!(stdout.contains("math.tlb"), "stdout: {stdout}");

    // A second build must produce byte-identical archive bytes.
    let rebuild = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(rebuild.status.success(), "rebuild failed");
    let second = fs::read(&tlb_path).expect("read tlb");
    assert_eq!(first, second, "tlb archive is not deterministic");

    // The package still produces the shared library used by the dynamic host.
    assert!(
        plugin_lib(&dir).is_file(),
        "plugin shared library missing at {}",
        plugin_lib(&dir).display()
    );
    assert!(dir.join("dist").join("math").exists());
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert!(run.status.success(), "run failed");
    assert!(text(&run).contains("3\n"), "stdout: {}", text(&run));
}

#[test]
fn static_build_unpacks_tess_sources_from_tlb() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("static-tlb");
    // Produce the `.tlb` first (dynamic build), then discard the source.
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(build.status.success(), "initial build failed");
    assert!(tlb_of(&dir).is_file());
    use_tlb_only(&dir);
    set_mode(&dir, "static");
    let _ = fs::remove_file(exe(&dir, "main"));
    let static_build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        static_build.status.success(),
        "static tlb build failed: {}",
        String::from_utf8_lossy(&static_build.stderr)
    );
    // The unpacked source is materialised under dist/<alias>/src.
    assert!(dir
        .join("dist")
        .join("math")
        .join("src")
        .join("math.tess")
        .is_file());
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert!(run.status.success(), "static run failed");
    let stdout = text(&run);
    assert!(stdout.contains("3\n"), "stdout: {stdout}");
    let build_stdout = text(&static_build);
    assert!(build_stdout.contains("bundled math"), "stdout: {build_stdout}");
}

#[test]
fn dynamic_build_generates_shared_library_from_tlb_mb() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("dynamic-tlb");
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(build.status.success(), "initial build failed");
    use_tlb_only(&dir);
    // Remove the previously built shared library so the rebuild must recreate
    // it from the archive's `plugin.mb`.
    let _ = fs::remove_file(plugin_lib(&dir));
    let _ = fs::remove_file(exe(&dir, "main"));
    let dynamic_build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        dynamic_build.status.success(),
        "dynamic tlb build failed: {}",
        String::from_utf8_lossy(&dynamic_build.stderr)
    );
    assert!(
        plugin_lib(&dir).is_file(),
        "shared library was not rebuilt from plugin.mb"
    );
    let run = run_exe(&exe(&dir, "main"), &dir);
    assert!(run.status.success(), "dynamic tlb run failed");
    assert!(text(&run).contains("3\n"), "stdout: {}", text(&run));
}

fn tessrc_target_triple() -> &'static str {
    tessrc::target::TargetSpec::host_triple()
}

#[test]
fn corrupt_tlb_fails_closed() {
    if !native_backend_available() {
        return;
    }
    let dir = temp_project("corrupt");
    let mut bytes = tlb::pack_tlb(
        "math",
        tessrc_target_triple(),
        "math.tess",
        1,
        "fnv1a64:0",
        b"{\"schema\":\"tess-abi/1\"}",
        b"/* h */",
        b"TMB1",
        &[("math.tess".to_string(), "pub fn f() -> Int { return 1; }\n".to_string())],
        &[],
    )
    .expect("pack");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::create_dir_all(dir.join("dist").join("math")).expect("mkdir");
    fs::write(tlb_of(&dir), &bytes).expect("write corrupt tlb");
    use_tlb_only(&dir);
    let build = tessrc(
        &dir,
        &["build", "--manifest", "tess.toml", "host/src/main.tess"],
    );
    assert!(
        !build.status.success(),
        "corrupt tlb must fail closed: {}",
        text(&build)
    );
    assert!(
        !exe(&dir, "main").exists(),
        "no executable may be written for a corrupt tlb"
    );
}


fn runtime_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("runtime")
}

fn bootstrap_compiler(skip: &mut bool) -> Option<&'static Path> {
    static BUILT: OnceLock<Option<PathBuf>> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let cap = memguard::budget_for(1536, "v06_tlb bootstrap")?;
        let dir = std::env::temp_dir().join(format!("tess-v066-tlb-boot-{}", std::process::id()));
        let output = dir.join(if cfg!(windows) { "tessc.exe" } else { "tessc" });
        let entry = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("compiler-tess")
            .join("src")
            .join("90_main.tess");
        let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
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
fn bootstrap_and_reference_tlb_are_identical() {
    let mut skip = false;
    let Some(compiler) = bootstrap_compiler(&mut skip) else {
        eprintln!("skipped bootstrap_and_reference_tlb_are_identical: memory budget");
        return;
    };
    let dir = temp_project("parity");
    let ref_dir = dir.join("ref");
    let boot_dir = dir.join("boot");
    copy_dir(&fixture(), &ref_dir);
    copy_dir(&fixture(), &boot_dir);
    let ref_build = Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&ref_dir)
        .output()
        .expect("reference plugin build");
    assert!(ref_build.status.success(), "reference build failed");
    let linker = env!("CARGO_BIN_EXE_tess-link");
    let boot_build = Command::new(compiler)
        .args(["build", "--manifest", "tess.toml", "host/src/main.tess"])
        .current_dir(&boot_dir)
        .env("TESS_LINK", linker)
        .env("TESS_RUNTIME_DIR", runtime_dir())
        .output()
        .expect("bootstrap plugin build");
    assert!(
        boot_build.status.success(),
        "bootstrap build failed: {}{}",
        String::from_utf8_lossy(&boot_build.stdout),
        String::from_utf8_lossy(&boot_build.stderr)
    );
    let ref_tlb = fs::read(tlb_of(&ref_dir)).expect("reference tlb");
    let boot_tlb = fs::read(tlb_of(&boot_dir)).expect("bootstrap tlb");
    assert_eq!(ref_tlb, boot_tlb, "tessrc and tessc `.tlb` must be byte-identical");
    let ref_run = run_exe(&exe(&ref_dir, "main"), &ref_dir);
    let boot_run = run_exe(&exe(&boot_dir, "main"), &boot_dir);
    assert_eq!(text(&ref_run), text(&boot_run));
    let _ = fs::remove_dir_all(&dir);
}
