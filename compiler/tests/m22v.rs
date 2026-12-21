//! v0.5 M22V: local-variable DWARF in `--debug` builds.
//!
//! Parameters and source-level locals must appear as `DW_TAG_formal_parameter`
//! / `DW_TAG_variable` children with a `DW_AT_type` reference and a
//! `DW_AT_location` of `DW_OP_fbreg -offset`. Internal lowering temporaries
//! must stay out of the debug info, non-debug builds must not change, and the
//! Windows host runs the whole thing with `PATH` poisoned so no GNU `as` or C
//! compiler can be used.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::pe;

const DW_TAG_COMPILE_UNIT: u64 = 0x11;
const DW_TAG_POINTER_TYPE: u64 = 0x0f;
const DW_TAG_BASE_TYPE: u64 = 0x24;
const DW_TAG_SUBPROGRAM: u64 = 0x2e;
const DW_TAG_FORMAL_PARAMETER: u64 = 0x05;
const DW_TAG_VARIABLE: u64 = 0x34;

const DW_AT_NAME: u64 = 0x03;
const DW_AT_LOCATION: u64 = 0x02;
const DW_AT_FRAME_BASE: u64 = 0x40;
const DW_AT_TYPE: u64 = 0x49;
const DW_AT_ENCODING: u64 = 0x3e;
const DW_AT_BYTE_SIZE: u64 = 0x0b;

const DW_FORM_ADDR: u64 = 0x01;
const DW_FORM_DATA1: u64 = 0x0b;
const DW_FORM_STRP: u64 = 0x0e;
const DW_FORM_REF4: u64 = 0x13;
const DW_FORM_SEC_OFFSET: u64 = 0x17;
const DW_FORM_EXPRLOC: u64 = 0x18;
const DW_FORM_FLAG_PRESENT: u64 = 0x19;

const DW_OP_FBREG: u8 = 0x91;
const DW_OP_REG6: u8 = 0x56;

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
        std::env::temp_dir().join(format!("tess-m22v-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn self_hosted_command(dir: &Path) -> Command {
    let path = dir.join("empty-path");
    fs::create_dir_all(&path).expect("create empty PATH dir");
    let mut command = tessrc();
    command
        .env("PATH", &path)
        .env("TESS_AS", path.join("missing-as"))
        .env("TESS_CC", path.join("missing-cc"))
        .env("TESS_RUNTIME_DIR", repo_runtime());
    command
}

fn fixture_source() -> &'static str {
    concat!(
        "fn twice(value: Int) -> Int {\n",
        "    return value * 2;\n",
        "}\n",
        "\n",
        "fn main() -> Unit {\n",
        "    let answer: Int = twice(21);\n",
        "    var total: Int = answer + 1;\n",
        "    let label: String = \"v\";\n",
        "    print(label + total.to_string() + \"\\n\");\n",
        "    return;\n",
        "}\n",
    )
}

fn build(dir: &Path, name: &str, source: &Path, debug: bool) -> PathBuf {
    let output = dir.join(name);
    let status = self_hosted_command(dir)
        .arg("build")
        .args(if debug { &["--debug"][..] } else { &[][..] })
        .arg("-o")
        .arg(&output)
        .arg(source)
        .status()
        .expect("run tessrc build");
    assert!(status.success(), "build failed (debug={debug})");
    output
}

fn run_program(path: &Path) -> (Option<i32>, String) {
    let output = Command::new(path).output().expect("run program");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
    )
}

fn read_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().expect("u16"))
}

fn read_u32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().expect("u32"))
}

fn read_u64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("u64"))
}

fn read_uleb(data: &[u8], cursor: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = data[*cursor];
        *cursor += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

fn read_sleb(data: &[u8], cursor: &mut usize) -> i64 {
    let mut value = 0i64;
    let mut shift = 0u32;
    loop {
        let byte = data[*cursor];
        *cursor += 1;
        value |= i64::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if shift < 64 && byte & 0x40 != 0 {
                value |= -1i64 << shift;
            }
            return value;
        }
    }
}

#[derive(Clone)]
struct Abbrev {
    tag: u64,
    children: bool,
    attrs: Vec<(u64, u64)>,
}

fn parse_abbrev(data: &[u8]) -> BTreeMap<u64, Abbrev> {
    let mut map = BTreeMap::new();
    let mut cursor = 0usize;
    loop {
        let code = read_uleb(data, &mut cursor);
        if code == 0 {
            return map;
        }
        let tag = read_uleb(data, &mut cursor);
        let children = data[cursor] != 0;
        cursor += 1;
        let mut attrs = Vec::new();
        loop {
            let attribute = read_uleb(data, &mut cursor);
            let form = read_uleb(data, &mut cursor);
            if attribute == 0 && form == 0 {
                break;
            }
            attrs.push((attribute, form));
        }
        map.insert(
            code,
            Abbrev {
                tag,
                children,
                attrs,
            },
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AttrValue {
    Unsigned(u64),
    Str(u32),
    Ref(u32),
    Expr(Vec<u8>),
    Flag,
}

#[derive(Clone)]
struct Die {
    offset: u32,
    tag: u64,
    attrs: Vec<(u64, AttrValue)>,
}

impl Die {
    fn attr(&self, name: u64) -> Option<&AttrValue> {
        self.attrs
            .iter()
            .find(|(attribute, _)| *attribute == name)
            .map(|(_, value)| value)
    }
}

fn parse_dies(info: &[u8], abbrevs: &BTreeMap<u64, Abbrev>) -> Vec<Die> {
    assert_eq!(read_u16(info, 4), 4, "DWARF version");
    let end = 4 + read_u32(info, 0) as usize;
    let mut dies = Vec::new();
    let mut cursor = 11; // CU header: length, version, abbrev offset, address size
    read_siblings(info, &mut cursor, end, abbrevs, &mut dies);
    dies
}

fn read_siblings(
    info: &[u8],
    cursor: &mut usize,
    end: usize,
    abbrevs: &BTreeMap<u64, Abbrev>,
    dies: &mut Vec<Die>,
) {
    while *cursor < end {
        let offset = *cursor as u32;
        let code = read_uleb(info, cursor);
        if code == 0 {
            return;
        }
        let abbrev = abbrevs
            .get(&code)
            .unwrap_or_else(|| panic!("unknown abbrev code {code} at {offset}"));
        let mut attrs = Vec::new();
        for (attribute, form) in &abbrev.attrs {
            let value = match *form {
                DW_FORM_ADDR => {
                    let value = read_u64(info, *cursor);
                    *cursor += 8;
                    AttrValue::Unsigned(value)
                }
                DW_FORM_DATA1 => {
                    let value = u64::from(info[*cursor]);
                    *cursor += 1;
                    AttrValue::Unsigned(value)
                }
                DW_FORM_STRP => {
                    let value = read_u32(info, *cursor);
                    *cursor += 4;
                    AttrValue::Str(value)
                }
                DW_FORM_REF4 => {
                    let value = read_u32(info, *cursor);
                    *cursor += 4;
                    AttrValue::Ref(value)
                }
                DW_FORM_SEC_OFFSET => {
                    *cursor += 4;
                    AttrValue::Unsigned(0)
                }
                DW_FORM_EXPRLOC => {
                    let length = read_uleb(info, cursor) as usize;
                    let bytes = info[*cursor..*cursor + length].to_vec();
                    *cursor += length;
                    AttrValue::Expr(bytes)
                }
                DW_FORM_FLAG_PRESENT => AttrValue::Flag,
                other => panic!("unexpected DWARF form {other:#x} at {offset}"),
            };
            attrs.push((*attribute, value));
        }
        let children = abbrev.children;
        let tag = abbrev.tag;
        dies.push(Die { offset, tag, attrs });
        if children {
            read_siblings(info, cursor, end, abbrevs, dies);
        }
    }
}

fn die_name<'a>(die: &Die, strings: &'a [u8]) -> Option<&'a str> {
    let Some(AttrValue::Str(offset)) = die.attr(DW_AT_NAME) else {
        return None;
    };
    let start = *offset as usize;
    let end = start + strings[start..].iter().position(|byte| *byte == 0)?;
    std::str::from_utf8(&strings[start..end]).ok()
}

fn find_die<'a>(dies: &'a [Die], tag: u64, name: &str, strings: &[u8]) -> &'a Die {
    dies.iter()
        .find(|die| die.tag == tag && die_name(die, strings) == Some(name))
        .unwrap_or_else(|| panic!("missing DIE tag {tag:#x} named `{name}`"))
}

fn assert_fbreg_location(die: &Die) {
    let Some(AttrValue::Expr(expression)) = die.attr(DW_AT_LOCATION) else {
        panic!("DIE at {} has no location expression", die.offset);
    };
    assert_eq!(
        expression.first(),
        Some(&DW_OP_FBREG),
        "location must use DW_OP_fbreg: {expression:?}"
    );
    let mut cursor = 1usize;
    let offset = read_sleb(expression, &mut cursor);
    assert!(offset < 0, "fbreg offset must be negative, got {offset}");
}

#[test]
fn debug_build_records_parameters_locals_and_types() {
    let dir = temp_dir("info");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = build(&dir, "app.exe", &source, true);

    let (code, stdout) = run_program(&output);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "v43\n");

    let bytes = fs::read(&output).expect("read executable");
    let image = pe::read_image(&bytes).expect("read PE image");
    let abbrev = &image.section(".debug_abbrev").expect(".debug_abbrev").data;
    let info = &image.section(".debug_info").expect(".debug_info").data;
    let strings = &image.section(".debug_str").expect(".debug_str").data;

    let abbrevs = parse_abbrev(abbrev);
    let tags: Vec<u64> = abbrevs.values().map(|abbrev| abbrev.tag).collect();
    for required in [
        DW_TAG_COMPILE_UNIT,
        DW_TAG_SUBPROGRAM,
        DW_TAG_FORMAL_PARAMETER,
        DW_TAG_VARIABLE,
        DW_TAG_BASE_TYPE,
        DW_TAG_POINTER_TYPE,
    ] {
        assert!(tags.contains(&required), "missing abbrev tag {required:#x}");
    }

    let dies = parse_dies(info, &abbrevs);

    let twice = find_die(&dies, DW_TAG_SUBPROGRAM, "tess_fn_twice", strings);
    assert!(
        matches!(twice.attr(DW_AT_FRAME_BASE), Some(AttrValue::Expr(expr)) if expr == &[DW_OP_REG6]),
        "subprogram frame base must be rbp"
    );

    let value = find_die(&dies, DW_TAG_FORMAL_PARAMETER, "value", strings);
    assert_fbreg_location(value);
    assert_eq!(
        find_die(&dies, DW_TAG_SUBPROGRAM, "tess_fn_main", strings).tag,
        DW_TAG_SUBPROGRAM
    );

    for local in ["answer", "total", "label"] {
        let die = find_die(&dies, DW_TAG_VARIABLE, local, strings);
        assert_fbreg_location(die);
    }

    let i64_type = find_die(&dies, DW_TAG_BASE_TYPE, "i64", strings);
    assert_eq!(
        i64_type.attr(DW_AT_ENCODING),
        Some(&AttrValue::Unsigned(0x05)),
        "i64 must be DW_ATE_signed"
    );
    assert_eq!(
        i64_type.attr(DW_AT_BYTE_SIZE),
        Some(&AttrValue::Unsigned(8))
    );
    let Some(AttrValue::Ref(target)) = value.attr(DW_AT_TYPE) else {
        panic!("parameter `value` lacks a type reference");
    };
    assert_eq!(*target, i64_type.offset, "`value` must reference i64");

    let string_type = find_die(&dies, DW_TAG_POINTER_TYPE, "string", strings);
    let Some(AttrValue::Ref(target)) =
        find_die(&dies, DW_TAG_VARIABLE, "label", strings).attr(DW_AT_TYPE)
    else {
        panic!("`label` lacks a type reference");
    };
    assert_eq!(*target, string_type.offset, "`label` must reference string");

    assert!(
        !dies
            .iter()
            .filter_map(|die| die_name(die, strings))
            .any(|name| name.starts_with("std_") || name.ends_with("_index")),
        "internal lowering temporaries must not leak into DWARF"
    );
}

#[test]
fn debug_asm_carries_tessdbgvar_only_with_debug() {
    let dir = temp_dir("asm");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");

    let debug_output = dir.join("debug");
    let status = self_hosted_command(&dir)
        .arg("build")
        .arg("--debug")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&debug_output)
        .arg(&source)
        .status()
        .expect("run tessrc build --debug --emit-asm");
    assert!(status.success(), "debug asm build failed");
    let asm = fs::read_to_string(dir.join("debug.s")).expect("read debug.s");
    assert!(asm.contains(".tessdbgvar tess_fn_twice p"));
    assert!(asm.contains(" value"));
    assert!(asm.contains(".tessdbgvar tess_fn_main v"));
    assert!(asm.contains(" answer"));
    assert!(asm.contains(" total"));
    assert!(!asm.contains("std_"), "internal temporaries leaked:\n{asm}");

    let plain_output = dir.join("plain");
    let status = self_hosted_command(&dir)
        .arg("build")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&plain_output)
        .arg(&source)
        .status()
        .expect("run tessrc build --emit-asm");
    assert!(status.success(), "plain asm build failed");
    let plain = fs::read_to_string(dir.join("plain.s")).expect("read plain.s");
    assert!(
        !plain.contains("tessdbgvar"),
        "plain builds must not emit debug directives"
    );
}

#[test]
fn debug_build_is_deterministic_and_plain_has_no_debug_sections() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");

    let first = build(&dir, "first.exe", &source, true);
    let second = build(&dir, "second.exe", &source, true);
    let first_bytes = fs::read(&first).expect("read first");
    let second_bytes = fs::read(&second).expect("read second");
    assert_eq!(
        first_bytes, second_bytes,
        "debug builds must be byte-identical"
    );

    let plain = build(&dir, "plain.exe", &source, false);
    let plain_bytes = fs::read(&plain).expect("read plain");
    let image = pe::read_image(&plain_bytes).expect("read plain PE image");
    assert!(
        image
            .sections()
            .iter()
            .all(|section| !section.name.starts_with(".debug_")),
        "plain builds must not emit debug sections"
    );
}
