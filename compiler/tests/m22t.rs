//! v0.5 M22T: Windows x64 DWARF debug information carried by PE images.
//!
//! The tests run on a Windows x86-64 host with `PATH` poisoned and
//! `TESS_AS`/`TESS_CC` pointing at missing files, so a fallback to GNU `as`
//! or a C compiler fails loudly. Debug builds must carry the four `.debug_*`
//! sections through long PE section names (COFF string table), keep
//! `.pdata`/`.xdata` as the Windows unwind data (no `.eh_frame`), run normally
//! and be byte-for-byte deterministic.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::pe;
use tessrc::obj::{ObjectFile, SectionKind};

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
        std::env::temp_dir().join(format!("tess-m22t-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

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

fn run_program(path: &Path) -> (Option<i32>, String, String) {
    let output = Command::new(path).output().expect("run program");
    (
        output.status.code(),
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

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("u64"))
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

fn build_debug(dir: &Path, name: &str, source: &Path) -> PathBuf {
    let output = dir.join(name);
    let status = self_hosted_command(dir)
        .arg("build")
        .arg("--debug")
        .arg("-o")
        .arg(&output)
        .arg(source)
        .status()
        .expect("run tessrc build --debug");
    assert!(status.success(), "debug build failed");
    output
}

fn skip_uleb(data: &[u8], mut cursor: usize) -> usize {
    while data[cursor] & 0x80 != 0 {
        cursor += 1;
    }
    cursor + 1
}

fn skip_sleb(data: &[u8], mut cursor: usize) -> usize {
    while data[cursor] & 0x80 != 0 {
        cursor += 1;
    }
    cursor + 1
}

/// `DW_LNE_set_address` operands from a DWARF 4 line program.
fn line_addresses(data: &[u8]) -> Vec<u64> {
    let unit_length = read_u32(data, 0) as usize;
    assert_eq!(read_u16(data, 4), 4, "DWARF version");
    let header_length = read_u32(data, 6) as usize;
    let start = 10 + header_length;
    let end = 4 + unit_length;
    let mut cursor = start;
    let mut addresses = Vec::new();
    while cursor < end {
        let opcode = data[cursor];
        if opcode == 0 {
            let length = data[cursor + 1] as usize;
            let subopcode = data[cursor + 2];
            if subopcode == 2 && length == 9 {
                addresses.push(read_u64(data, cursor + 3));
            }
            cursor += 2 + length;
        } else {
            cursor += match opcode {
                2 | 4 | 5 | 12 => skip_uleb(data, cursor + 1),
                3 => skip_sleb(data, cursor + 1),
                9 => cursor + 3,
                _ => cursor + 1,
            };
        }
    }
    addresses
}

#[test]
fn debug_build_carries_dwarf_in_pe_and_runs() {
    let dir = temp_dir("build");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = build_debug(&dir, "app.exe", &source);

    let (code, stdout, stderr) = run_program(&output);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout.trim(), "42");

    let bytes = fs::read(&output).expect("read executable");
    let image = pe::read_image(&bytes).expect("read PE image");
    let names: Vec<&str> = image.sections().iter().map(|s| s.name.as_str()).collect();
    for required in [
        ".debug_abbrev",
        ".debug_info",
        ".debug_line",
        ".debug_str",
    ] {
        assert!(
            names.iter().any(|name| *name == required),
            "missing {required}; got {names:?}"
        );
    }
    assert!(
        !names.iter().any(|name| *name == ".eh_frame"),
        "Windows must use .pdata/.xdata, not .eh_frame: {names:?}"
    );
    assert!(names.iter().any(|name| *name == ".pdata"));

    // Long names are stored as `/offset` and resolved through the trailing
    // COFF string table.
    let pe_offset = read_u32(&bytes, 0x3c) as usize;
    let section_count = read_u16(&bytes, pe_offset + 6) as usize;
    let optional_size = read_u16(&bytes, pe_offset + 20) as usize;
    let symbol_pointer = read_u32(&bytes, pe_offset + 12) as usize;
    assert_ne!(symbol_pointer, 0, "COFF string table pointer");
    let table = pe_offset + 24 + optional_size;
    let mut saw_long_name = false;
    for index in 0..section_count {
        let raw = &bytes[table + index * 40..table + index * 40 + 8];
        if raw.starts_with(b"/") {
            saw_long_name = true;
            assert!(
                raw.iter().skip(1).all(|byte| byte.is_ascii_digit() || *byte == 0),
                "long section name must be `/offset`: {raw:?}"
            );
        }
    }
    assert!(saw_long_name, "`.debug_*` names must use /offset headers");

    let info = &image.section(".debug_info").expect(".debug_info").data;
    assert_eq!(read_u16(info, 4), 4, "DWARF version");
    let line = &image.section(".debug_line").expect(".debug_line").data;
    assert!(
        line.windows(8).any(|window| window == b"app.tess".as_slice()),
        ".debug_line must name the source file"
    );
    let text = image.section(".text").expect(".text");
    let low = image.image_base() + text.virtual_address as u64;
    let high = low + text.virtual_size.max(text.raw_size) as u64;
    let addresses = line_addresses(line);
    assert!(!addresses.is_empty(), "line table has no set_address");
    for address in addresses {
        assert!(
            address >= low && address < high,
            "line address 0x{address:x} outside .text 0x{low:x}..0x{high:x}"
        );
    }
    let strings = &image.section(".debug_str").expect(".debug_str").data;
    assert!(
        strings
            .windows(12)
            .any(|window| window == b"tess_fn_main".as_slice()),
        ".debug_str must name functions"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn debug_build_is_byte_deterministic() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let first = build_debug(&dir, "app1.exe", &source);
    let second = build_debug(&dir, "app2.exe", &source);
    assert_eq!(
        fs::read(&first).expect("read first"),
        fs::read(&second).expect("read second"),
        "debug PE must be byte-identical across builds"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_debug_build_has_no_debug_sections() {
    let dir = temp_dir("plain");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = dir.join("plain.exe");
    let status = self_hosted_command(&dir)
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc build");
    assert!(status.success());
    let bytes = fs::read(&output).expect("read executable");
    let image = pe::read_image(&bytes).expect("read PE image");
    assert!(
        !image
            .sections()
            .iter()
            .any(|section| section.name.starts_with(".debug_")),
        "plain builds must not emit debug sections"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn emit_obj_debug_carries_coff_debug_sections() {
    let dir = temp_dir("obj");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let mut outputs = Vec::new();
    for name in ["app1.obj", "app2.obj"] {
        let output = dir.join(name);
        let status = self_hosted_command(&dir)
            .arg("build")
            .arg("--debug")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&output)
            .arg(&source)
            .status()
            .expect("run tessrc --emit-obj --debug");
        assert!(status.success());
        outputs.push(output);
    }
    let first = fs::read(&outputs[0]).expect("read object");
    let second = fs::read(&outputs[1]).expect("read object");
    assert_eq!(first, second, "debug COFF objects must be deterministic");

    let object = ObjectFile::parse(&first).expect("parse COFF object");
    let debug: Vec<&str> = object
        .sections
        .iter()
        .filter(|section| section.kind == SectionKind::Debug)
        .map(|section| section.name.as_str())
        .collect();
    for required in [
        ".debug_abbrev",
        ".debug_info",
        ".debug_line",
        ".debug_str",
    ] {
        assert!(debug.contains(&required), "missing {required}: {debug:?}");
    }
    assert!(
        !object
            .sections
            .iter()
            .any(|section| section.kind == SectionKind::EhFrame),
        "Windows COFF objects must not carry .eh_frame"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn debug_test_subcommand_runs() {
    let dir = temp_dir("test");
    let source = dir.join("t.tess");
    fs::write(
        &source,
        concat!(
            "fn add(a: Int, b: Int) -> Int {\n",
            "    return a + b;\n",
            "}\n",
            "\n",
            "test \"adds\" {\n",
            "    assert(add(2, 3) == 5, \"adds\");\n",
            "}\n",
            "\n",
            "fn main() -> Unit {\n",
            "    return;\n",
            "}\n",
        ),
    )
    .expect("write source");
    let output = self_hosted_command(&dir)
        .arg("test")
        .arg("--debug")
        .arg(&source)
        .output()
        .expect("run tessrc test --debug");
    assert!(
        output.status.success(),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ok 1 - adds"), "stdout: {stdout}");
    let _ = fs::remove_dir_all(&dir);
}
