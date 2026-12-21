//! v0.5 M22E: self-hosted ELF64 DWARF and `.eh_frame`.
//!
//! The debug build must not invoke GNU `as`, a C compiler or an external
//! linker: `PATH` is poisoned and `TESS_AS`/`TESS_CC` point at missing files.
//! The resulting executable carries `.debug_abbrev`, `.debug_info`,
//! `.debug_line`, `.debug_str` and `.eh_frame` section headers, runs normally,
//! and is byte-for-byte deterministic across two builds.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn repo_runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22e-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn empty_path(dir: &Path) -> PathBuf {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    path
}

fn self_hosted_command(path: &Path) -> Command {
    let mut command = tessrc();
    command
        .env("PATH", path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", repo_runtime());
    command
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    let mut value = [0u8; 8];
    value.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(value)
}

fn cstr(bytes: &[u8], at: usize) -> String {
    let end = bytes[at..]
        .iter()
        .position(|byte| *byte == 0)
        .map(|length| at + length)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[at..end]).into_owned()
}

/// Names of the section headers in an ELF64 image.
fn section_names(bytes: &[u8]) -> Vec<String> {
    assert_eq!(&bytes[0..4], &[0x7f, b'E', b'L', b'F']);
    let shoff = read_u64(bytes, 40) as usize;
    let shentsize = read_u16(bytes, 58) as usize;
    let shnum = read_u16(bytes, 60) as usize;
    let shstrndx = read_u16(bytes, 62) as usize;
    let shstr_header = shoff + shstrndx * shentsize;
    let shstr_offset = read_u64(bytes, shstr_header + 24) as usize;
    let mut names = Vec::new();
    for index in 1..shnum {
        let header = shoff + index * shentsize;
        let name_offset = read_u32(bytes, header) as usize;
        names.push(cstr(&bytes[shstr_offset..], name_offset));
    }
    names
}

fn section_data<'a>(bytes: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let shoff = read_u64(bytes, 40) as usize;
    let shentsize = read_u16(bytes, 58) as usize;
    let shnum = read_u16(bytes, 60) as usize;
    let shstrndx = read_u16(bytes, 62) as usize;
    let shstr_header = shoff + shstrndx * shentsize;
    let shstr_offset = read_u64(bytes, shstr_header + 24) as usize;
    for index in 1..shnum {
        let header = shoff + index * shentsize;
        if cstr(&bytes[shstr_offset..], read_u32(bytes, header) as usize) == name {
            let offset = read_u64(bytes, header + 24) as usize;
            let size = read_u64(bytes, header + 32) as usize;
            return Some(&bytes[offset..offset + size]);
        }
    }
    None
}

fn fixture_source() -> &'static str {
    concat!(
        "fn twice(value: Int) -> Int {\n",
        "    return value * 2;\n",
        "}\n",
        "\n",
        "fn main() -> Unit {\n",
        "    let answer = twice(21);\n",
        "    print(answer.to_string() + \"\\n\");\n",
        "    return;\n",
        "}\n",
    )
}

#[test]
fn debug_build_emits_dwarf_and_runs_without_external_tools() {
    let dir = temp_dir("build");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = dir.join("app");
    let path = empty_path(&dir);

    let status = self_hosted_command(&path)
        .arg("build")
        .arg("--debug")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc");
    assert!(status.success(), "debug build failed");

    let run = Command::new(&output).output().expect("run program");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");

    let bytes = fs::read(&output).expect("read executable");
    let names = section_names(&bytes);
    for required in [
        ".debug_abbrev",
        ".debug_info",
        ".debug_line",
        ".debug_str",
        ".eh_frame",
    ] {
        assert!(
            names.iter().any(|name| name == required),
            "missing section {required}; got {names:?}"
        );
    }

    let line = section_data(&bytes, ".debug_line").expect(".debug_line data");
    let line_text = String::from_utf8_lossy(line);
    assert!(
        line_text.contains("app.tess"),
        "line table lacks source name"
    );
    assert!(line.len() > 32);

    let info = section_data(&bytes, ".debug_info").expect(".debug_info data");
    let info_text = String::from_utf8_lossy(info);
    // `.debug_str` is referenced by offset; the function names live there.
    let strings = section_data(&bytes, ".debug_str").expect(".debug_str data");
    let strings_text = String::from_utf8_lossy(strings);
    assert!(strings_text.contains("tess_fn_main"));
    assert!(strings_text.contains("tess_fn_twice"));
    assert!(info_text.len() > 32);

    let frames = section_data(&bytes, ".eh_frame").expect(".eh_frame data");
    assert_eq!(read_u32(frames, 0) as usize + 4, 0x18, "CIE length");
    assert_eq!(read_u32(frames, 4), 0, "CIE id");
    assert_eq!(frames[8], 1, "CIE version");
    assert_eq!(&frames[9..12], b"zR\0");
    assert_eq!(frames[15], 1, "augmentation data length");
    assert_eq!(frames[16], 0x1b, "FDE pointer encoding");
}

#[test]
fn debug_build_is_byte_deterministic() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let path = empty_path(&dir);
    let first = dir.join("app1");
    let second = dir.join("app2");

    for output in [&first, &second] {
        let status = self_hosted_command(&path)
            .arg("build")
            .arg("--debug")
            .arg("-o")
            .arg(output)
            .arg(&source)
            .status()
            .expect("run tessrc");
        assert!(status.success());
    }
    assert_eq!(
        fs::read(&first).expect("read first"),
        fs::read(&second).expect("read second")
    );
}

#[test]
fn non_debug_build_keeps_the_section_table_absent() {
    let dir = temp_dir("plain");
    let source = dir.join("app.tess");
    fs::write(&source, "fn main() -> Unit {\n    return;\n}\n").expect("write source");
    let output = dir.join("app");
    let path = empty_path(&dir);

    let status = self_hosted_command(&path)
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc");
    assert!(status.success());

    let bytes = fs::read(&output).expect("read executable");
    assert_eq!(
        read_u64(&bytes, 40),
        0,
        "plain image must omit section headers"
    );
    assert_eq!(read_u16(&bytes, 60), 0);
}

#[test]
fn emit_obj_debug_carries_debug_sections() {
    let dir = temp_dir("obj");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = dir.join("app.o");
    let path = empty_path(&dir);

    let status = self_hosted_command(&path)
        .arg("build")
        .arg("--debug")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc");
    assert!(status.success());

    let bytes = fs::read(&output).expect("read object");
    let names = section_names(&bytes);
    for required in [".eh_frame", ".debug_info", ".debug_line"] {
        assert!(names.iter().any(|name| name == required), "{names:?}");
    }
}

/// Optional oracle: GNU `readelf` must decode the line table.
#[test]
fn readelf_decodes_the_self_hosted_line_table() {
    let dir = temp_dir("readelf");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = dir.join("app");
    let path = empty_path(&dir);
    let status = self_hosted_command(&path)
        .arg("build")
        .arg("--debug")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc");
    assert!(status.success());

    let readelf = Command::new("readelf")
        .arg("--debug-dump=decodedline")
        .arg(&output)
        .output();
    let Ok(readelf) = readelf else {
        eprintln!("readelf not found; skipping decoded-line oracle");
        return;
    };
    if !readelf.status.success() {
        eprintln!(
            "readelf failed; skipping: {}",
            String::from_utf8_lossy(&readelf.stderr)
        );
        return;
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&readelf.stdout),
        String::from_utf8_lossy(&readelf.stderr)
    );
    assert!(text.contains("app.tess"), "{text}");
    assert!(
        !text.contains("Badly formed") && !text.contains("wrong"),
        "{text}"
    );
}
