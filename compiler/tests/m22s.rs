//! v0.5 M22S tests: lazy PLT binding for Linux ELF dynamic images.
//!
//! The system `cc` is used only to build and run the `dlopen(RTLD_LAZY)` probe
//! (a test oracle); the product link path is the self-hosted linker alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::asm;
use tessc::link::{link, LinkOptions};
use tessc::obj::ObjectFormat;

const DT_NULL: i64 = 0;
const DT_PLTRELSZ: i64 = 2;
const DT_PLTGOT: i64 = 3;
const DT_PLTREL: i64 = 20;
const DT_JMPREL: i64 = 23;
const DT_BIND_NOW: i64 = 24;
const DT_FLAGS: i64 = 30;
const DT_FLAGS_1: i64 = 0x6fff_fffb;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const R_X86_64_JUMP_SLOT: u64 = 7;
const GOT_RESERVED: u64 = 3;

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22s-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_object(dir: &Path, name: &str, source: &str) -> PathBuf {
    let object = asm::assemble(source, ObjectFormat::Elf64).expect("assemble test object");
    let bytes = object.write().expect("encode test object");
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write test object");
    path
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

#[derive(Debug, Clone, Copy)]
struct ProgramHeader {
    p_type: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

fn program_headers(bytes: &[u8]) -> Vec<ProgramHeader> {
    let phoff = read_u64(bytes, 32) as usize;
    let phentsize = read_u16(bytes, 54) as usize;
    let phnum = read_u16(bytes, 56) as usize;
    (0..phnum)
        .map(|index| {
            let at = phoff + index * phentsize;
            ProgramHeader {
                p_type: read_u32(bytes, at),
                offset: read_u64(bytes, at + 8),
                vaddr: read_u64(bytes, at + 16),
                filesz: read_u64(bytes, at + 32),
            }
        })
        .collect()
}

fn dynamic_header(headers: &[ProgramHeader]) -> ProgramHeader {
    *headers
        .iter()
        .find(|header| header.p_type == PT_DYNAMIC)
        .expect("PT_DYNAMIC must be present")
}

fn dynamic_entries(bytes: &[u8], headers: &[ProgramHeader]) -> Vec<(i64, u64)> {
    let header = dynamic_header(headers);
    let mut entries = Vec::new();
    let mut at = header.offset as usize;
    let end = at + header.filesz as usize;
    while at + 16 <= end {
        let tag = read_u64(bytes, at) as i64;
        let value = read_u64(bytes, at + 8);
        entries.push((tag, value));
        if tag == DT_NULL {
            break;
        }
        at += 16;
    }
    entries
}

fn dynamic_value(entries: &[(i64, u64)], tag: i64) -> Option<u64> {
    entries
        .iter()
        .find(|(entry_tag, _)| *entry_tag == tag)
        .map(|(_, value)| *value)
}

fn vaddr_to_offset(headers: &[ProgramHeader], address: u64) -> usize {
    let header = headers
        .iter()
        .find(|header| {
            header.p_type == PT_LOAD
                && address >= header.vaddr
                && address < header.vaddr + header.filesz
        })
        .expect("address must fall inside a PT_LOAD segment");
    (header.offset + (address - header.vaddr)) as usize
}

fn read_at_vaddr<'a>(
    bytes: &'a [u8],
    headers: &[ProgramHeader],
    address: u64,
    len: usize,
) -> &'a [u8] {
    let at = vaddr_to_offset(headers, address);
    &bytes[at..at + len]
}

fn entry_address(slot_value: u64) -> u64 {
    // The initial GOT slot points at the `push` instruction 6 bytes into the
    // stub, so the stub itself starts 6 bytes earlier.
    slot_value - 6
}

/// Asserts the lazy PLT shape and returns `(plt0, first_stub, got_base)`.
fn assert_lazy_plt(bytes: &[u8], headers: &[ProgramHeader]) -> (u64, u64, u64) {
    let entries = dynamic_entries(bytes, headers);
    assert!(
        !entries.iter().any(|(tag, _)| *tag == DT_BIND_NOW),
        "DT_BIND_NOW must not be present: {entries:?}"
    );
    assert!(
        !entries.iter().any(|(tag, _)| *tag == DT_FLAGS),
        "DT_FLAGS must not be present: {entries:?}"
    );
    assert!(
        !entries.iter().any(|(tag, _)| *tag == DT_FLAGS_1),
        "DT_FLAGS_1 must not be present: {entries:?}"
    );
    let got_base = dynamic_value(&entries, DT_PLTGOT).expect("DT_PLTGOT");
    let jmprel = dynamic_value(&entries, DT_JMPREL).expect("DT_JMPREL");
    assert_eq!(
        dynamic_value(&entries, DT_PLTREL),
        Some(7),
        "DT_PLTREL must be DT_RELA"
    );
    assert_eq!(
        dynamic_value(&entries, DT_PLTRELSZ),
        Some(24),
        "one import must produce one PLT relocation"
    );

    // `.rela.plt` keeps one JUMP_SLOT per import.
    let rela = read_at_vaddr(bytes, headers, jmprel, 24);
    let offset = read_u64(rela, 0);
    let info = read_u64(rela, 8);
    assert_eq!(offset, got_base + 8 * GOT_RESERVED, "JUMP_SLOT GOT slot");
    assert_eq!(
        info & 0xffff_ffff,
        R_X86_64_JUMP_SLOT,
        "relocation type must be R_X86_64_JUMP_SLOT"
    );

    // GOT[0] is `&_DYNAMIC`; the loader owns GOT[1]/GOT[2].
    let dynamic = dynamic_header(headers);
    assert_eq!(
        read_u64(read_at_vaddr(bytes, headers, got_base, 8), 0),
        dynamic.vaddr,
        "GOT[0] must point at the dynamic table"
    );
    assert_eq!(
        read_u64(read_at_vaddr(bytes, headers, got_base + 8, 8), 0),
        0,
        "GOT[1] must be zero before the loader fills it"
    );
    assert_eq!(
        read_u64(read_at_vaddr(bytes, headers, got_base + 16, 8), 0),
        0,
        "GOT[2] must be zero before the loader fills it"
    );

    // The initial slot value points at the stub's `push` instruction.
    let first_stub = entry_address(read_u64(
        read_at_vaddr(bytes, headers, got_base + 8 * GOT_RESERVED, 8),
        0,
    ));
    let plt0 = first_stub - 16;

    let plt0_bytes = read_at_vaddr(bytes, headers, plt0, 16);
    assert_eq!(&plt0_bytes[0..2], &[0xff, 0x35], "PLT0 push GOT[1]");
    assert_eq!(&plt0_bytes[6..8], &[0xff, 0x25], "PLT0 jmp GOT[2]");
    assert_eq!(
        &plt0_bytes[12..16],
        &[0x0f, 0x1f, 0x40, 0x00],
        "PLT0 padding"
    );

    let stub = read_at_vaddr(bytes, headers, first_stub, 16);
    assert_eq!(&stub[0..2], &[0xff, 0x25], "stub jmp GOT slot");
    assert_eq!(stub[6], 0x68, "stub pushes its relocation index");
    assert_eq!(stub[11], 0xe9, "stub jumps to PLT0");

    (plt0, first_stub, got_base)
}

fn link_dynamic(inputs: Vec<PathBuf>, output: &Path, shared: bool) -> tessc::link::LinkSummary {
    link(&LinkOptions {
        inputs,
        output: output.to_path_buf(),
        target: "x86_64-unknown-linux-gnu".to_string(),
        entry: None,
        print_map: false,
        shared,
        exports: Vec::new(),
    })
    .expect("self-hosted link")
}

#[test]
fn dynamic_executable_uses_lazy_binding_and_runs() {
    let dir = temp_dir("exec");
    let object = write_object(
        &dir,
        "dlerror.o",
        ".text\n.globl _start\n.type _start, @function\n_start:\n\tcall dlerror\n\txorq %rdi, %rdi\n\tmovl $231, %eax\n\tsyscall\n",
    );
    let executable = dir.join("program");
    let summary = link_dynamic(vec![object.clone()], &executable, false);
    assert_eq!(summary.dynamic_imports, vec!["dlerror".to_string()]);

    let bytes = fs::read(&executable).expect("read executable");
    let headers = program_headers(&bytes);
    let (plt0, stub, got_base) = assert_lazy_plt(&bytes, &headers);
    assert_eq!(stub, plt0 + 16);

    // The first use of `dlerror` goes through the lazy resolver.
    let status = Command::new(&executable)
        .status()
        .expect("run dynamically linked executable");
    assert_eq!(status.code(), Some(0));

    // Same inputs must produce byte-identical images.
    let second = dir.join("program2");
    link_dynamic(vec![object], &second, false);
    assert_eq!(
        fs::read(&executable).expect("read first"),
        fs::read(&second).expect("read second")
    );
    assert_eq!(got_base % 8, 0);
}

#[test]
fn shared_object_uses_lazy_binding_and_loads_with_rtld_lazy() {
    let dir = temp_dir("shared");
    let object = write_object(
        &dir,
        "lazy.o",
        ".text\n.globl lazy_add\n.type lazy_add, @function\nlazy_add:\n\tcall dlerror\n\tmovl $42, %eax\n\tret\n",
    );
    let library = dir.join("liblazy.so");
    let summary = link_dynamic(vec![object.clone()], &library, true);
    assert_eq!(summary.dynamic_imports, vec!["dlerror".to_string()]);
    assert!(summary.exports.iter().any(|name| name == "lazy_add"));

    let bytes = fs::read(&library).expect("read shared object");
    assert_eq!(&bytes[..4], &[0x7f, b'E', b'L', b'F']);
    assert_eq!(read_u16(&bytes, 16), 3, "e_type must be ET_DYN");
    let headers = program_headers(&bytes);
    assert_lazy_plt(&bytes, &headers);

    // Determinism.
    let second = dir.join("liblazy2.so");
    link_dynamic(vec![object], &second, true);
    assert_eq!(
        fs::read(&library).expect("read first"),
        fs::read(&second).expect("read second")
    );

    let probe_source = r#"
#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    void *handle = dlopen(argv[1], RTLD_LAZY);
    if (handle == 0) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 2; }
    int (*fn)(void) = (int (*)(void))dlsym(handle, "lazy_add");
    if (fn == 0) { fprintf(stderr, "dlsym: %s\n", dlerror()); return 3; }
    return fn() == 42 ? 0 : 4;
}
"#;
    let Some(probe) = build_probe(&dir, probe_source) else {
        return;
    };
    let status = Command::new(&probe)
        .arg(&library)
        .status()
        .expect("run lazy probe");
    assert_eq!(status.code(), Some(0), "RTLD_LAZY dlopen/call failed");
}

fn build_probe(dir: &Path, source: &str) -> Option<PathBuf> {
    let source_path = dir.join("probe.c");
    fs::write(&source_path, source).expect("write probe");
    let probe = dir.join("probe");
    let compile = Command::new("cc")
        .arg("-o")
        .arg(&probe)
        .arg(&source_path)
        .arg("-ldl")
        .output();
    match compile {
        Ok(output) if output.status.success() => Some(probe),
        Ok(output) => {
            eprintln!(
                "skipping lazy shared-object probe: cc failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            None
        }
        Err(error) => {
            eprintln!("skipping lazy shared-object probe: cc not available ({error})");
            None
        }
    }
}
