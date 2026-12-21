//! v0.5 M22W: DWARF `.debug_loc` scope ranges for nested-scope locals.
//!
//! Locals declared inside a nested lexical block must get a
//! `DW_AT_location` of `DW_FORM_sec_offset` pointing at a `.debug_loc`
//! location list whose address range covers exactly that block. Parameters
//! and function-body locals keep a `DW_OP_fbreg` expression location. Plain
//! builds must not emit `.debug_loc` or `.tessdbgscope`, and the host runs
//! the compiler with `PATH` poisoned so no GNU `as` or C compiler is used.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::obj::{pe, ObjectFile, RelocKind};

const DW_TAG_COMPILE_UNIT: u64 = 0x11;
const DW_TAG_SUBPROGRAM: u64 = 0x2e;
const DW_TAG_FORMAL_PARAMETER: u64 = 0x05;
const DW_TAG_VARIABLE: u64 = 0x34;

const DW_AT_NAME: u64 = 0x03;
const DW_AT_LOW_PC: u64 = 0x11;
const DW_AT_HIGH_PC: u64 = 0x12;
const DW_AT_LOCATION: u64 = 0x02;

const DW_FORM_ADDR: u64 = 0x01;
const DW_FORM_DATA1: u64 = 0x0b;
const DW_FORM_STRP: u64 = 0x0e;
const DW_FORM_REF4: u64 = 0x13;
const DW_FORM_SEC_OFFSET: u64 = 0x17;
const DW_FORM_EXPRLOC: u64 = 0x18;
const DW_FORM_FLAG_PRESENT: u64 = 0x19;

const DW_OP_FBREG: u8 = 0x91;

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
        std::env::temp_dir().join(format!("tess-m22w-{label}-{}-{stamp}", std::process::id()));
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

/// `bonus` is declared in a nested `if` block and `i` is the `for` variable;
/// `total` and `answer` live in the function body scope.
fn fixture_source() -> &'static str {
    concat!(
        "fn compute(value: Int) -> Int {\n",
        "    var total: Int = 0;\n",
        "    if (value > 0) {\n",
        "        let bonus: Int = value + 1;\n",
        "        total = bonus;\n",
        "    }\n",
        "    for (i in 0..3) {\n",
        "        total = total + i;\n",
        "    }\n",
        "    return total;\n",
        "}\n",
        "\n",
        "fn main() -> Unit {\n",
        "    let answer: Int = compute(4);\n",
        "    print(answer.to_string() + \"\\n\");\n",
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
    SecOffset(u32),
    Flag,
}

#[derive(Clone)]
struct Die {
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
        let code = read_uleb(info, cursor);
        if code == 0 {
            return;
        }
        let abbrev = abbrevs
            .get(&code)
            .unwrap_or_else(|| panic!("unknown abbrev code {code}"));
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
                    let value = read_u32(info, *cursor);
                    *cursor += 4;
                    AttrValue::SecOffset(value)
                }
                DW_FORM_EXPRLOC => {
                    let length = read_uleb(info, cursor) as usize;
                    let bytes = info[*cursor..*cursor + length].to_vec();
                    *cursor += length;
                    AttrValue::Expr(bytes)
                }
                DW_FORM_FLAG_PRESENT => AttrValue::Flag,
                other => panic!("unexpected DWARF form {other:#x}"),
            };
            attrs.push((*attribute, value));
        }
        let children = abbrev.children;
        let tag = abbrev.tag;
        dies.push(Die { tag, attrs });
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

/// Decoded `.debug_loc` entry for one variable.
struct Location {
    base: u64,
    start: u64,
    end: u64,
    expression: Vec<u8>,
}

fn read_location(loc: &[u8], offset: u32) -> Location {
    let mut cursor = offset as usize;
    let selector = read_u64(loc, cursor);
    cursor += 8;
    assert_eq!(
        selector,
        u64::MAX,
        "location list must start with a base-address selection entry"
    );
    let base = read_u64(loc, cursor);
    cursor += 8;
    let start = read_u64(loc, cursor);
    cursor += 8;
    let end = read_u64(loc, cursor);
    cursor += 8;
    let length = read_u16(loc, cursor) as usize;
    cursor += 2;
    let expression = loc[cursor..cursor + length].to_vec();
    cursor += length;
    // End-of-list marker.
    assert_eq!(read_u64(loc, cursor), 0);
    assert_eq!(read_u64(loc, cursor + 8), 0);
    Location {
        base,
        start,
        end,
        expression,
    }
}

fn function_bounds(die: &Die) -> (u64, u64) {
    let Some(AttrValue::Unsigned(low)) = die.attr(DW_AT_LOW_PC) else {
        panic!("subprogram has no DW_AT_low_pc");
    };
    let Some(AttrValue::Unsigned(high)) = die.attr(DW_AT_HIGH_PC) else {
        panic!("subprogram has no DW_AT_high_pc");
    };
    (*low, *high)
}

#[test]
fn nested_scope_locals_use_debug_loc_lists() {
    let dir = temp_dir("info");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = build(&dir, "app.exe", &source, true);

    let run = Command::new(&output).output().expect("run program");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"), "8\n");

    let bytes = fs::read(&output).expect("read executable");
    let image = pe::read_image(&bytes).expect("read PE image");
    let abbrev = &image.section(".debug_abbrev").expect(".debug_abbrev").data;
    let info = &image.section(".debug_info").expect(".debug_info").data;
    let strings = &image.section(".debug_str").expect(".debug_str").data;
    let loc = &image.section(".debug_loc").expect(".debug_loc").data;

    let abbrevs = parse_abbrev(abbrev);
    let has_sec_offset_variable = abbrevs.values().any(|abbrev| {
        abbrev.tag == DW_TAG_VARIABLE
            && abbrev
                .attrs
                .iter()
                .any(|(attribute, form)| *attribute == DW_AT_LOCATION && *form == DW_FORM_SEC_OFFSET)
    });
    assert!(
        has_sec_offset_variable,
        "missing DW_TAG_variable abbreviation with a sec_offset location"
    );

    let dies = parse_dies(info, &abbrevs);
    let compute = find_die(&dies, DW_TAG_SUBPROGRAM, "tess_fn_compute", strings);
    let (low, high) = function_bounds(compute);
    let size = high - low;

    for name in ["bonus", "i"] {
        let die = find_die(&dies, DW_TAG_VARIABLE, name, strings);
        let Some(AttrValue::SecOffset(offset)) = die.attr(DW_AT_LOCATION) else {
            panic!("`{name}` must use a .debug_loc location list");
        };
        let location = read_location(loc, *offset);
        assert_eq!(location.base, low, "`{name}` base must be the function start");
        assert!(
            location.start < location.end,
            "`{name}` must have a non-empty range: {}..{}",
            location.start,
            location.end
        );
        assert!(
            location.end <= size,
            "`{name}` range {}..{} exceeds function size {size}",
            location.start,
            location.end
        );
        assert_eq!(
            location.expression.first(),
            Some(&DW_OP_FBREG),
            "`{name}` location expression must use DW_OP_fbreg"
        );
        let mut cursor = 1usize;
        let frame_offset = read_sleb(&location.expression, &mut cursor);
        assert!(
            frame_offset < 0,
            "`{name}` fbreg offset must be negative, got {frame_offset}"
        );
    }

    // Function-body locals stay function-wide expression locations.
    for name in ["total", "answer"] {
        let die = find_die(&dies, DW_TAG_VARIABLE, name, strings);
        assert!(
            matches!(die.attr(DW_AT_LOCATION), Some(AttrValue::Expr(_))),
            "`{name}` must keep a DW_OP_fbreg expression location"
        );
    }

    // Parameters never use location lists.
    let value = find_die(&dies, DW_TAG_FORMAL_PARAMETER, "value", strings);
    assert!(matches!(
        value.attr(DW_AT_LOCATION),
        Some(AttrValue::Expr(_))
    ));

    // The compile unit is still present and typed.
    assert!(dies.iter().any(|die| die.tag == DW_TAG_COMPILE_UNIT));
}

#[test]
fn debug_asm_carries_scope_markers_only_with_debug() {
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
    assert!(asm.contains(".tessdbgscope tess_fn_compute"));
    assert!(asm.contains(" s\n"), "missing scope start marker:\n{asm}");
    assert!(asm.contains(" e\n"), "missing scope end marker:\n{asm}");
    assert!(asm.contains(".tessdbgvar tess_fn_compute v"), "missing var record:\n{asm}");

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
    assert!(!plain.contains("tessdbgscope"));
}

#[test]
fn debug_object_carries_debug_loc_relocations() {
    let dir = temp_dir("obj");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");
    let output = dir.join("app.obj");
    let status = self_hosted_command(&dir)
        .arg("build")
        .arg("--debug")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status()
        .expect("run tessrc --emit-obj --debug --no-link");
    assert!(status.success());

    let bytes = fs::read(&output).expect("read object");
    let object = ObjectFile::parse(&bytes).expect("parse COFF object");
    let loc = object
        .sections
        .iter()
        .find(|section| section.name == ".debug_loc")
        .expect("missing .debug_loc");
    assert!(!loc.data.is_empty(), "empty .debug_loc");
    assert!(
        loc.relocs
            .iter()
            .any(|reloc| reloc.kind == RelocKind::Abs64 && reloc.symbol == "tess_fn_compute"),
        "`.debug_loc` must relocate its base address to the function"
    );

    let info = object
        .sections
        .iter()
        .find(|section| section.name == ".debug_info")
        .expect("missing .debug_info");
    assert!(
        info.relocs
            .iter()
            .any(|reloc| reloc.kind == RelocKind::SecRel && reloc.symbol == ".Ldebug_loc"),
        "`DW_AT_location` must be a section-relative .debug_loc reference"
    );
    assert!(
        object.symbols.iter().any(|symbol| symbol.name == ".Ldebug_loc"),
        "missing .debug_loc anchor symbol"
    );
}

#[test]
fn plain_build_has_no_debug_loc_and_debug_is_deterministic() {
    let dir = temp_dir("deterministic");
    let source = dir.join("app.tess");
    fs::write(&source, fixture_source()).expect("write source");

    let first = build(&dir, "first.exe", &source, true);
    let second = build(&dir, "second.exe", &source, true);
    assert_eq!(
        fs::read(&first).expect("read first"),
        fs::read(&second).expect("read second"),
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
        "plain builds must not emit .debug_* sections"
    );
}
