//! M22K integration tests: self-hosted Windows x64 PE32+ DLLs.
//!
//! The tests build COFF objects with the self-hosted assembler, link them with
//! `tess-link`'s PE path in `--shared` mode and inspect the PE32+ image and its
//! `.edata` export directory with a small in-test reader.

#![cfg(target_arch = "x86_64")]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::asm;
use tessrc::link::{self, LinkOptions, LinkSummary};
use tessrc::obj::archive::write_coff_archive;
use tessrc::obj::ObjectFormat;

const TARGET: &str = "x86_64-pc-windows-msvc";

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22k-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn object(source: &str) -> Vec<u8> {
    asm::assemble(source, ObjectFormat::CoffX64)
        .expect("assemble COFF object")
        .write()
        .expect("write COFF object")
}

#[derive(Debug)]
struct Linked {
    dir: PathBuf,
    bytes: Vec<u8>,
    summary: LinkSummary,
}

fn link_inputs(
    label: &str,
    output_name: &str,
    objects: &[Vec<u8>],
    archives: &[Vec<u8>],
    entry: Option<&str>,
    shared: bool,
    exports: &[&str],
) -> (PathBuf, Result<Linked, String>) {
    let dir = temp_dir(label);
    let mut inputs = Vec::new();
    for (index, data) in objects.iter().enumerate() {
        let path = dir.join(format!("obj{index}.obj"));
        fs::write(&path, data).expect("write object");
        inputs.push(path);
    }
    for (index, data) in archives.iter().enumerate() {
        let path = dir.join(format!("lib{index}.lib"));
        fs::write(&path, data).expect("write archive");
        inputs.push(path);
    }
    let output = dir.join(output_name);
    let result = link::link(&LinkOptions {
        inputs,
        output: output.clone(),
        target: TARGET.to_string(),
        entry: entry.map(str::to_string),
        print_map: false,
        shared,
        exports: exports.iter().map(|name| name.to_string()).collect(),
    
        allow_imports: Vec::new(),})
    .and_then(|summary| {
        Ok(Linked {
            dir: dir.clone(),
            bytes: fs::read(&output).expect("read linked image"),
            summary,
        })
    });
    (dir, result)
}

// ---------------------------------------------------------------------------
// Minimal PE32+ reader
// ---------------------------------------------------------------------------

struct PeSection {
    name: String,
    virtual_size: u32,
    rva: u32,
    raw_size: u32,
    raw_offset: u32,
}

struct Pe {
    bytes: Vec<u8>,
    characteristics: u16,
    entry_rva: u32,
    directories: Vec<(u32, u32)>,
    sections: Vec<PeSection>,
}

impl Pe {
    fn parse(bytes: &[u8]) -> Self {
        assert_eq!(&bytes[0..2], b"MZ");
        let e_lfanew = read_u32(bytes, 0x3c) as usize;
        assert_eq!(&bytes[e_lfanew..e_lfanew + 4], b"PE\0\0");
        let characteristics = read_u16(bytes, e_lfanew + 22);
        let section_count = read_u16(bytes, e_lfanew + 6) as usize;
        let optional_size = read_u16(bytes, e_lfanew + 20) as usize;
        let opt = e_lfanew + 24;
        assert_eq!(read_u16(bytes, opt), 0x20b, "PE32+ optional header");
        let entry_rva = read_u32(bytes, opt + 16);
        let mut directories = Vec::new();
        for index in 0..16 {
            directories.push((
                read_u32(bytes, opt + 112 + index * 8),
                read_u32(bytes, opt + 116 + index * 8),
            ));
        }
        let table = opt + optional_size;
        let mut sections = Vec::new();
        for index in 0..section_count {
            let at = table + index * 40;
            let raw_name = &bytes[at..at + 8];
            let end = raw_name.iter().position(|byte| *byte == 0).unwrap_or(8);
            sections.push(PeSection {
                name: String::from_utf8_lossy(&raw_name[..end]).into_owned(),
                virtual_size: read_u32(bytes, at + 8),
                rva: read_u32(bytes, at + 12),
                raw_size: read_u32(bytes, at + 16),
                raw_offset: read_u32(bytes, at + 20),
            });
        }
        Self {
            bytes: bytes.to_vec(),
            characteristics,
            entry_rva,
            directories,
            sections,
        }
    }

    fn section(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|section| section.name == name)
    }

    fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        for section in &self.sections {
            let span = section.virtual_size.max(section.raw_size);
            if rva >= section.rva && rva - section.rva < span {
                return Some(section.raw_offset as usize + (rva - section.rva) as usize);
            }
        }
        None
    }

    fn read_cstr(&self, rva: u32) -> String {
        let offset = self.rva_to_offset(rva).expect("RVA maps to a section");
        let rest = &self.bytes[offset..];
        let end = rest
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    fn field(&self, rva: u32) -> usize {
        self.rva_to_offset(rva).expect("RVA maps to a section")
    }

    fn exports(&self) -> ExportTable {
        let (directory_rva, directory_size) = self.directories[0];
        assert_ne!(directory_rva, 0, "export directory present");
        assert!(directory_size >= 40);
        let at = self.field(directory_rva);
        let name = read_u32(&self.bytes, at + 12);
        let base = read_u32(&self.bytes, at + 16);
        let function_count = read_u32(&self.bytes, at + 20);
        let name_count = read_u32(&self.bytes, at + 24);
        let functions = read_u32(&self.bytes, at + 28);
        let names = read_u32(&self.bytes, at + 32);
        let ordinals = read_u32(&self.bytes, at + 36);
        let mut table = ExportTable {
            dll_name: self.read_cstr(name),
            base,
            functions: Vec::new(),
            names: Vec::new(),
            ordinals: Vec::new(),
        };
        for index in 0..function_count {
            let entry = self.field(functions + index * 4);
            table.functions.push(read_u32(&self.bytes, entry));
        }
        for index in 0..name_count {
            let name_rva = read_u32(&self.bytes, self.field(names + index * 4));
            table.names.push(self.read_cstr(name_rva));
            let ordinal_at = self.field(ordinals + index * 2);
            table.ordinals.push(read_u16(&self.bytes, ordinal_at));
        }
        table
    }
}

struct ExportTable {
    dll_name: String,
    base: u32,
    functions: Vec<u32>,
    names: Vec<String>,
    ordinals: Vec<u16>,
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("u16"))
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("u32"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

const TWO_EXPORTS: &str = r#"
.text
.globl tess_fn_zeta
.type tess_fn_zeta, @function
tess_fn_zeta:
    movl $2, %eax
    ret
.globl tess_fn_add
.type tess_fn_add, @function
tess_fn_add:
    leaq 1(%rcx), %rax
    ret
tess_internal:
    xorl %eax, %eax
    ret
"#;

#[test]
fn dll_exports_input_globals_sorted_by_name() {
    let (dir, result) = link_inputs(
        "exports",
        "demo.dll",
        &[object(TWO_EXPORTS)],
        &[],
        None,
        true,
        &[],
    );
    let linked = result.expect("link DLL");
    let pe = Pe::parse(&linked.bytes);

    // IMAGE_FILE_DLL, no entry point, export table present, no imports.
    assert_eq!(pe.characteristics & 0x2000, 0x2000, "IMAGE_FILE_DLL");
    assert_eq!(pe.entry_rva, 0, "DLLs have no default entry point");
    assert!(pe.section(".edata").is_some());
    assert!(pe.section(".idata").is_none(), "no imports expected");

    let exports = pe.exports();
    assert_eq!(exports.dll_name, "demo.dll");
    assert_eq!(exports.base, 1);
    assert_eq!(
        exports.names,
        vec!["tess_fn_add".to_string(), "tess_fn_zeta".to_string()]
    );
    assert_eq!(exports.ordinals, vec![0, 1]);
    assert_eq!(exports.functions.len(), 2);
    assert_eq!(
        linked.summary.exports,
        vec!["tess_fn_add".to_string(), "tess_fn_zeta".to_string()]
    );
    assert!(linked.summary.shared);

    // Every exported RVA resolves to the symbol's final address in `.text`.
    let text = pe.section(".text").expect(".text");
    for (index, name) in exports.names.iter().enumerate() {
        let (_, address) = linked
            .summary
            .symbols
            .iter()
            .find(|(symbol, _)| symbol == name)
            .expect("exported symbol in map");
        assert_eq!(
            exports.functions[index] as u64,
            address - 0x1_4000_0000,
            "EAT entry for {name}"
        );
        assert!(
            exports.functions[index] >= text.rva
                && exports.functions[index] < text.rva + text.virtual_size
        );
    }

    // Non-global symbols are not exported.
    assert!(!exports.names.iter().any(|name| name == "tess_internal"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn requested_archive_exports_are_pulled_without_exposing_the_archive() {
    let input = object(
        ".text\n.globl tess_fn_add\n.type tess_fn_add, @function\ntess_fn_add:\n    leaq 1(%rcx), %rax\n    ret\n",
    );
    let member = object(
        r#"
.text
.globl tess_abi_version
.type tess_abi_version, @function
tess_abi_version:
    movl $1, %eax
    ret
.globl tess_abi_hidden
.type tess_abi_hidden, @function
tess_abi_hidden:
    movl $9, %eax
    ret
"#,
    );
    let archive = write_coff_archive(&[("helpers.lib".to_string(), member)]).expect("archive");

    let (dir, result) = link_inputs(
        "archive-export",
        "plugin.dll",
        &[input],
        &[archive],
        None,
        true,
        &["tess_abi_version"],
    );
    let linked = result.expect("link DLL with archive export");
    let pe = Pe::parse(&linked.bytes);
    let exports = pe.exports();
    assert_eq!(
        exports.names,
        vec!["tess_abi_version".to_string(), "tess_fn_add".to_string()]
    );
    assert_eq!(
        linked.summary.exports,
        vec!["tess_abi_version".to_string(), "tess_fn_add".to_string()]
    );
    // The archive member is linked (both symbols resolve) but only the
    // explicitly requested helper is exported.
    assert!(linked
        .summary
        .symbols
        .iter()
        .any(|(name, _)| name == "tess_abi_hidden"));
    assert!(!exports.names.iter().any(|name| name == "tess_abi_hidden"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dll_output_is_deterministic() {
    let first = link_inputs(
        "det-a",
        "demo.dll",
        &[object(TWO_EXPORTS)],
        &[],
        None,
        true,
        &[],
    );
    let second = link_inputs(
        "det-b",
        "demo.dll",
        &[object(TWO_EXPORTS)],
        &[],
        None,
        true,
        &[],
    );
    let first = first.1.expect("first link");
    let second = second.1.expect("second link");
    assert_eq!(first.bytes, second.bytes);
    let _ = fs::remove_dir_all(first.dir);
    let _ = fs::remove_dir_all(second.dir);
}

#[test]
fn dll_with_no_exported_globals_fails_closed() {
    let local_only = object(".text\ntess_internal:\n    ret\n");
    let (dir, result) = link_inputs("empty", "empty.dll", &[local_only], &[], None, true, &[]);
    let error = result.expect_err("DLL without exports must fail");
    assert!(error.contains("no exported symbols"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dll_requested_export_must_resolve() {
    let input = object(".text\n.globl tess_fn_add\ntess_fn_add:\n    ret\n");
    let (dir, result) = link_inputs(
        "missing-export",
        "bad.dll",
        &[input],
        &[],
        None,
        true,
        &["tess_abi_version"],
    );
    let error = result.expect_err("missing requested export must fail");
    assert!(
        error.contains("undefined symbol: tess_abi_version"),
        "{error}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dll_entry_symbol_is_optional_and_resolved_when_given() {
    let source = r#"
.text
.globl tess_fn_add
.type tess_fn_add, @function
tess_fn_add:
    ret
.globl DllMain
.type DllMain, @function
DllMain:
    movl $1, %eax
    ret
"#;
    let (dir, result) = link_inputs(
        "entry",
        "entry.dll",
        &[object(source)],
        &[],
        Some("DllMain"),
        true,
        &[],
    );
    let linked = result.expect("link DLL with entry");
    let pe = Pe::parse(&linked.bytes);
    let (_, address) = linked
        .summary
        .symbols
        .iter()
        .find(|(name, _)| name == "DllMain")
        .expect("DllMain in map");
    assert_eq!(pe.entry_rva as u64, address - 0x1_4000_0000);
    assert_eq!(linked.summary.entry, "DllMain");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cli_links_shared_pe_target() {
    let dir = temp_dir("cli");
    let object_path = dir.join("lib.obj");
    fs::write(&object_path, object(TWO_EXPORTS)).expect("write object");
    let library = dir.join("demo.dll");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("link")
        .arg("--shared")
        .arg("--target")
        .arg(TARGET)
        .arg("-o")
        .arg(&library)
        .arg(&object_path)
        .output()
        .expect("run tessrc link");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&library).expect("read DLL");
    let pe = Pe::parse(&bytes);
    assert_eq!(pe.characteristics & 0x2000, 0x2000);
    let exports = pe.exports();
    assert_eq!(exports.dll_name, "demo.dll");
    assert_eq!(exports.names.len(), 2);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dll_rejects_elf_inputs() {
    let elf = asm::assemble(
        ".text\n.globl tess_fn_add\ntess_fn_add:\n    ret\n",
        ObjectFormat::Elf64,
    )
    .expect("assemble ELF")
    .write()
    .expect("write ELF");
    let (dir, result) = link_inputs("elf", "bad.dll", &[elf], &[], None, true, &[]);
    let error = result.expect_err("ELF input must fail");
    assert!(error.contains("COFF x64 objects only"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn executable_output_is_unchanged() {
    let source = ".text\n.globl _start\n.type _start, @function\n_start:\n    ret\n";
    let (dir, result) = link_inputs("exe", "app.exe", &[object(source)], &[], None, false, &[]);
    let linked = result.expect("link PE executable");
    let pe = Pe::parse(&linked.bytes);
    assert_eq!(pe.characteristics & 0x2000, 0, "no IMAGE_FILE_DLL");
    assert_eq!(pe.directories[0], (0, 0), "no export directory");
    assert!(!linked.summary.shared);
    assert!(linked.summary.exports.is_empty());
    assert_ne!(pe.entry_rva, 0);
    let _ = fs::remove_dir_all(dir);
}
