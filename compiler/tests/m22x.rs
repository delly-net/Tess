//! M22X integration tests: static Windows structured-exception (unwind) ABI
//! validation and the corrected `UNWIND_INFO` encoder.
//!
//! The tests build the `math` cdylib and a large-frame executable with the
//! self-hosted toolchain, then read them back with `tessrc::obj::pe`. Reading
//! validates `.pdata`/`.xdata` structurally, so a malformed table is rejected
//! by `abi verify --library` as well. No image is loaded or executed except
//! the large-frame program, and no C compiler is involved.

#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::pe;

static RUNTIME: OnceLock<PathBuf> = OnceLock::new();

fn repo_runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22x-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target dir");
    for entry in fs::read_dir(source).expect("read source dir") {
        let entry = entry.expect("read dir entry");
        let from = entry.path();
        let to = target.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy runtime file");
        }
    }
}

/// An isolated copy of the runtime tree with an archive rebuilt by the
/// current compiler, so a stale developer `tessrt.lib` cannot leak old unwind
/// encodings into the assertions.
fn runtime_dir() -> &'static Path {
    RUNTIME.get_or_init(|| {
        let target = temp_dir("runtime").join("runtime");
        copy_tree(&repo_runtime(), &target);
        let output = tessrc_command(&target)
            .args(["build-runtime", "--target", "x86_64-pc-windows-msvc"])
            .output()
            .expect("run tessrc build-runtime");
        assert!(
            output.status.success(),
            "build-runtime failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        target
    })
}

fn tessrc_command(runtime: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessrc"));
    command.env("TESS_RUNTIME_DIR", runtime);
    command
}

/// Build the `math` cdylib into `dir/dist` and return the DLL and manifest.
fn build_math_dll(dir: &Path) -> (PathBuf, PathBuf) {
    let manifest = fixture("cdylib/math/tess.toml");
    let dist = dir.join("dist");
    let output = tessrc_command(runtime_dir())
        .arg("build")
        .arg("--lib")
        .arg("--manifest")
        .arg(&manifest)
        .arg("-o")
        .arg(&dist)
        .output()
        .expect("run tessrc build --lib");
    assert!(
        output.status.success(),
        "cdylib build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        dist.join("math").join("math.dll"),
        dist.join("math").join("math.tessabi.json"),
    )
}

fn verify(manifest: &Path, dll: &Path) -> (Option<i32>, String) {
    let output = tessrc_command(runtime_dir())
        .arg("abi")
        .arg("verify")
        .arg(manifest)
        .arg("--library")
        .arg(dll)
        .output()
        .expect("run tessrc abi verify");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn section_bounds(section: &pe::PeSection) -> (u32, u32) {
    (
        section.virtual_address,
        section
            .virtual_address
            .saturating_add(section.virtual_size.max(section.raw_size)),
    )
}

#[test]
fn built_cdylib_unwind_tables_are_structurally_valid() {
    let dir = temp_dir("dll");
    let (dll, _manifest) = build_math_dll(&dir);
    let bytes = fs::read(&dll).expect("read DLL");
    let image = pe::read_dynamic(&bytes).expect("read_dynamic validates the unwind tables");
    let (text_start, text_end) = section_bounds(image.section(".text").expect(".text"));
    let entries = image.unwind();
    assert!(!entries.is_empty(), "DLL must carry .pdata entries");

    for entry in entries {
        assert!(
            entry.begin >= text_start && entry.end <= text_end,
            "range {:#x}..{:#x} is outside .text {:#x}..{:#x}",
            entry.begin,
            entry.end,
            text_start,
            text_end
        );
        assert!(entry.begin < entry.end);
        let info = &entry.info;
        assert_eq!(info.version, 1, "range {:#x}", entry.begin);
        assert_eq!(info.flags, 0, "range {:#x}", entry.begin);
        assert_eq!(info.frame_register, 5, "rbp frame register");
        assert_eq!(info.frame_offset, 0);
        assert!(info.chained.is_none(), "Tess output uses no chained unwind");

        let codes = &info.codes;
        assert!(codes.len() >= 2, "range {:#x}: {:?}", entry.begin, codes);
        // Descending prologue-end offsets: allocation, mov rbp/rsp, push rbp.
        for pair in codes.windows(2) {
            assert!(
                pair[0].offset >= pair[1].offset,
                "codes are not sorted: {:?}",
                codes
            );
        }
        let last = codes.last().expect("codes");
        assert_eq!((last.op, last.info, last.offset), (0, 5, 1));
        let second = &codes[codes.len() - 2];
        assert_eq!((second.op, second.offset), (3, 4));
        match codes.len() {
            2 => {
                assert_eq!(info.prolog_size, 4);
                assert_eq!(info.code_slots, 2);
            }
            3 => {
                let alloc = &codes[0];
                assert!(alloc.op == 1 || alloc.op == 2, "{:?}", codes);
                assert_eq!(alloc.offset, info.prolog_size);
                assert_eq!(
                    info.code_slots,
                    if alloc.op == 1 { 4 } else { 3 },
                    "CountOfCodes must include the UWOP_ALLOC_LARGE extra slot"
                );
            }
            other => panic!("unexpected unwind code count {other}: {codes:?}"),
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn large_frames_use_alloc_large_with_counted_extra_slot() {
    let dir = temp_dir("large");
    let source = dir.join("main.tess");
    let mut body = String::from("fn work(seed: Int) -> Int {\n");
    for index in 0..40 {
        body.push_str(&format!("    var v{index}: Int = seed + {index};\n"));
    }
    body.push_str("    return v0 + v39;\n}\n\nfn main() -> Unit {\n");
    body.push_str("    print(format(\"{}\\n\", work(1).to_string()));\n    return;\n}\n");
    fs::write(&source, body).expect("write source");
    let executable = dir.join("app.exe");
    let output = tessrc_command(runtime_dir())
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    assert!(
        output.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bytes = fs::read(&executable).expect("read EXE");
    let image = pe::read_image(&bytes).expect("read_image validates the unwind tables");
    let large = image
        .unwind()
        .iter()
        .find(|entry| entry.info.codes.first().is_some_and(|code| code.op == 1))
        .expect("a large frame must use UWOP_ALLOC_LARGE");
    let info = &large.info;
    assert_eq!(info.codes.len(), 3, "one code per prologue operation");
    let alloc = &info.codes[0];
    assert_eq!(alloc.op, 1, "UWOP_ALLOC_LARGE");
    assert_eq!(alloc.info, 0, "u16 size form");
    assert_eq!(alloc.offset, info.prolog_size);
    let stack = alloc.extra.expect("alloc size slot") as u32 * 8;
    assert!(stack > 128, "large frame expected, got {stack}");
    // CountOfCodes includes the extra slot of UWOP_ALLOC_LARGE.
    assert_eq!(info.code_slots, 4);
    assert_eq!(info.version, 1);
    assert_eq!(info.frame_register, 5);

    let run = Command::new(&executable).output().expect("run program");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "41\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tampered_unwind_version_is_rejected() {
    let dir = temp_dir("version");
    let (dll, manifest) = build_math_dll(&dir);
    let mut bytes = fs::read(&dll).expect("read DLL");
    let image = pe::read_dynamic(&bytes).expect("valid DLL");
    let xdata = image.section(".xdata").expect(".xdata");
    let at = xdata.raw_offset as usize;
    bytes[at] = 0x0f; // Version 7 (flags 1): unsupported.
    let error = pe::read_dynamic(&bytes).expect_err("tampered version must be rejected");
    assert!(
        error.contains("invalid PE unwind table") && error.contains("version"),
        "{error}"
    );

    let tampered = dir.join("tampered.dll");
    fs::write(&tampered, &bytes).expect("write tampered DLL");
    let (code, stderr) = verify(&manifest, &tampered);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("invalid PE unwind table"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tampered_runtime_function_range_is_rejected() {
    let dir = temp_dir("range");
    let (dll, manifest) = build_math_dll(&dir);
    let mut bytes = fs::read(&dll).expect("read DLL");
    let image = pe::read_dynamic(&bytes).expect("valid DLL");
    let pdata = image.section(".pdata").expect(".pdata");
    let at = pdata.raw_offset as usize;
    let begin = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("begin"));
    bytes[at + 4..at + 8].copy_from_slice(&begin.to_le_bytes()); // end == begin
    let error = pe::read_dynamic(&bytes).expect_err("empty range must be rejected");
    assert!(
        error.contains("invalid PE unwind table") && error.contains("range"),
        "{error}"
    );

    let tampered = dir.join("tampered.dll");
    fs::write(&tampered, &bytes).expect("write tampered DLL");
    let (code, stderr) = verify(&manifest, &tampered);
    assert_eq!(code, Some(2), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsorted_runtime_functions_are_rejected() {
    let dir = temp_dir("sorted");
    let (dll, manifest) = build_math_dll(&dir);
    let mut bytes = fs::read(&dll).expect("read DLL");
    let image = pe::read_dynamic(&bytes).expect("valid DLL");
    let pdata = image.section(".pdata").expect(".pdata");
    let at = pdata.raw_offset as usize;
    assert!(pdata.data.len() >= 24, "need two RUNTIME_FUNCTION records");
    let first = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("begin"));
    bytes[at + 12..at + 16].copy_from_slice(&first.to_le_bytes());
    let error = pe::read_dynamic(&bytes).expect_err("unsorted entries must be rejected");
    assert!(
        error.contains("invalid PE unwind table") && error.contains("sorted"),
        "{error}"
    );

    let tampered = dir.join("tampered.dll");
    fs::write(&tampered, &bytes).expect("write tampered DLL");
    let (code, stderr) = verify(&manifest, &tampered);
    assert_eq!(code, Some(2), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unwind_tables_are_deterministic() {
    let first_dir = temp_dir("det-a");
    let second_dir = temp_dir("det-b");
    let (first_dll, _) = build_math_dll(&first_dir);
    let (second_dll, _) = build_math_dll(&second_dir);
    let first_bytes = fs::read(&first_dll).expect("read first DLL");
    let second_bytes = fs::read(&second_dll).expect("read second DLL");
    assert_eq!(first_bytes, second_bytes, "DLL output must be reproducible");
    let _ = fs::remove_dir_all(&first_dir);
    let _ = fs::remove_dir_all(&second_dir);
}
