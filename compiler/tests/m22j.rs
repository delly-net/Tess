//! M22J integration tests: self-hosted Windows x64 PE/COFF linking.
//!
//! The tests build COFF objects with the self-hosted assembler, link them with
//! `tess-link`'s PE path and inspect the resulting PE32+ image with a small
//! in-test reader. A Windows x86-64 host also runs a minimal `ExitProcess`
//! program to verify the image is loadable.

#![cfg(target_arch = "x86_64")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::asm;
use tessc::link::{self, LinkOptions, LinkSummary};
use tessc::obj::archive::{read_coff_archive, write_coff_archive};
use tessc::obj::ObjectFormat;

const TARGET: &str = "x86_64-pc-windows-msvc";

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22j-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn object(source: &str) -> Vec<u8> {
    asm::assemble(source, ObjectFormat::CoffX64)
        .expect("assemble COFF object")
        .write()
        .expect("write COFF object")
}

fn link_inputs(
    label: &str,
    objects: &[Vec<u8>],
    archives: &[Vec<u8>],
    entry: Option<&str>,
    shared: bool,
) -> (PathBuf, Result<(Vec<u8>, LinkSummary), String>) {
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
    let output = dir.join("app.exe");
    let result = link::link(&LinkOptions {
        inputs,
        output: output.clone(),
        target: TARGET.to_string(),
        entry: entry.map(str::to_string),
        print_map: false,
        shared,
        exports: Vec::new(),
    })
    .and_then(|summary| Ok((fs::read(&output).expect("read linked image"), summary)));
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
    machine: u16,
    optional_magic: u16,
    entry_rva: u32,
    image_base: u64,
    section_alignment: u32,
    file_alignment: u32,
    directories: Vec<(u32, u32)>,
    sections: Vec<PeSection>,
}

impl Pe {
    fn parse(bytes: &[u8]) -> Self {
        assert_eq!(&bytes[0..2], b"MZ");
        let e_lfanew = read_u32(bytes, 0x3c) as usize;
        assert_eq!(&bytes[e_lfanew..e_lfanew + 4], b"PE\0\0");
        let machine = read_u16(bytes, e_lfanew + 4);
        let section_count = read_u16(bytes, e_lfanew + 6) as usize;
        let optional_size = read_u16(bytes, e_lfanew + 20) as usize;
        let opt = e_lfanew + 24;
        let optional_magic = read_u16(bytes, opt);
        let entry_rva = read_u32(bytes, opt + 16);
        let image_base = read_u64(bytes, opt + 24);
        let section_alignment = read_u32(bytes, opt + 32);
        let file_alignment = read_u32(bytes, opt + 36);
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
            machine,
            optional_magic,
            entry_rva,
            image_base,
            section_alignment,
            file_alignment,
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

    fn section_bytes(&self, name: &str) -> &[u8] {
        let section = self.section(name).expect("section exists");
        let start = section.raw_offset as usize;
        &self.bytes[start..start + section.raw_size as usize]
    }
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn links_coff_objects_to_pe_with_imports_and_relocations() {
    let source = r#"
.text
.globl _start
.type _start, @function
_start:
    subq $40, %rsp
    movl $0, %ecx
    call ExitProcess
    addq $40, %rsp
    ret
.globl helper
.type helper, @function
helper:
    ret
.data
.globl pointer
pointer:
    .quad helper
"#;
    let (dir, result) = link_inputs("pe", &[object(source)], &[], None, false);
    let (bytes, summary) = result.expect("link PE");
    let pe = Pe::parse(&bytes);

    assert_eq!(pe.machine, 0x8664);
    assert_eq!(pe.optional_magic, 0x20b);
    assert_eq!(pe.image_base, 0x140000000);
    assert_eq!(pe.section_alignment, 0x1000);
    assert_eq!(pe.file_alignment, 0x200);

    let text = pe.section(".text").expect(".text");
    let pdata = pe.section(".pdata").expect(".pdata");
    let xdata = pe.section(".xdata").expect(".xdata");
    let idata = pe.section(".idata").expect(".idata");
    let reloc = pe.section(".reloc").expect(".reloc");
    assert!(pdata.virtual_size > 0);
    assert!(xdata.virtual_size > 0);
    assert!(idata.virtual_size > 0);
    assert!(reloc.virtual_size > 0);

    assert!(pe.entry_rva >= text.rva && pe.entry_rva < text.rva + text.virtual_size);

    // Import descriptor names kernel32.dll; ILT/IAT entries name ExitProcess.
    let import_directory = pe.directories[1];
    assert_ne!(import_directory.0, 0);
    let descriptor = pe
        .rva_to_offset(import_directory.0)
        .expect("import descriptor");
    let ilt = read_u32(&pe.bytes, descriptor);
    let dll_name = read_u32(&pe.bytes, descriptor + 12);
    let iat = read_u32(&pe.bytes, descriptor + 16);
    assert_eq!(pe.read_cstr(dll_name), "kernel32.dll");
    let mut ilt_names = Vec::new();
    let mut ilt_at = pe.rva_to_offset(ilt).expect("ILT");
    let mut iat_at = pe.rva_to_offset(iat).expect("IAT");
    loop {
        let ilt_entry = read_u64(&pe.bytes, ilt_at);
        let iat_entry = read_u64(&pe.bytes, iat_at);
        if ilt_entry == 0 {
            assert_eq!(iat_entry, 0);
            break;
        }
        assert_eq!(ilt_entry, iat_entry);
        let name_rva = (ilt_entry as u32) + 2;
        ilt_names.push(pe.read_cstr(name_rva));
        ilt_at += 8;
        iat_at += 8;
    }
    assert_eq!(ilt_names, vec!["ExitProcess".to_string()]);

    // The call site goes through a `jmp qword ptr [rip+disp32]` thunk.
    assert!(pe
        .section_bytes(".text")
        .windows(2)
        .any(|window| window == [0xff, 0x25]));

    // `.pdata` is published through the exception directory.
    assert_eq!(pe.directories[3], (pdata.rva, pdata.virtual_size));

    // `.data`'s absolute pointer records a DIR64 base relocation.
    let reloc_directory = pe.directories[5];
    assert_eq!(reloc_directory, (reloc.rva, reloc.virtual_size));
    let reloc_at = pe
        .rva_to_offset(reloc_directory.0)
        .expect("base relocations");
    let block_size = read_u32(&pe.bytes, reloc_at + 4);
    assert!(block_size >= 10);
    let first_entry = read_u16(&pe.bytes, reloc_at + 8);
    assert_eq!(first_entry >> 12, 10, "IMAGE_REL_BASED_DIR64");

    assert_eq!(summary.dynamic_imports, vec!["ExitProcess".to_string()]);
    assert!(summary.symbols.iter().any(|(name, _)| name == "_start"));
    assert!(summary.symbols.iter().any(|(name, _)| name == "helper"));
    assert!(summary.map_text().contains("entry _start"));
    assert!(summary.map_text().contains("imports ExitProcess"));

    // Two links from identical inputs are byte-identical.
    let (dir2, result2) = link_inputs("pe-second", &[object(source)], &[], None, false);
    let (bytes2, _) = result2.expect("second link");
    assert_eq!(bytes, bytes2);

    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(dir2);
}

#[test]
fn coff_archive_writer_and_reader_are_deterministic() {
    let member =
        object(".text\n.globl archive_fn\n.type archive_fn, @function\narchive_fn:\n    ret\n");
    let first = write_coff_archive(&[("lib.obj".to_string(), member.clone())]).expect("archive");
    let second = write_coff_archive(&[("lib.obj".to_string(), member.clone())]).expect("archive");
    assert_eq!(first, second);

    let members = read_coff_archive(&first).expect("read archive");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name, "lib.obj");
    assert_eq!(members[0].data, member);

    // Long names go through the `//` table and read back intact.
    let long = write_coff_archive(&[("a-very-long-member-name.obj".to_string(), member.clone())])
        .expect("long-name archive");
    let members = read_coff_archive(&long).expect("read long-name archive");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name, "a-very-long-member-name.obj");
    assert_eq!(members[0].data, member);
}

#[test]
fn pulls_coff_archive_members_on_demand() {
    let library =
        object(".text\n.globl archive_fn\n.type archive_fn, @function\narchive_fn:\n    ret\n");
    let archive = write_coff_archive(&[("lib.obj".to_string(), library)]).expect("archive");
    let main = object(
        r#"
.text
.globl _start
.type _start, @function
_start:
    subq $40, %rsp
    call archive_fn
    addq $40, %rsp
    ret
"#,
    );
    let (dir, result) = link_inputs("archive", &[main], &[archive], None, false);
    let (bytes, summary) = result.expect("link archive");
    assert!(summary.symbols.iter().any(|(name, _)| name == "archive_fn"));
    assert!(!summary.symbols.iter().any(|(name, _)| name == "unused_fn"));
    let pe = Pe::parse(&bytes);
    assert!(pe.section(".idata").is_none(), "no imports expected");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn fails_closed_for_unsupported_inputs() {
    // Non-allowlisted undefined symbol.
    let missing = object(
        ".text\n.globl _start\n.type _start, @function\n_start:\n    call MissingSymbol\n    ret\n",
    );
    let (dir, result) = link_inputs("missing", &[missing], &[], None, false);
    let error = result.expect_err("missing symbol must fail");
    assert!(error.contains("undefined symbol: MissingSymbol"), "{error}");
    let _ = fs::remove_dir_all(dir);

    // Windows DLL output is not implemented in M22J.
    let minimal = object(".text\n.globl _start\n.type _start, @function\n_start:\n    ret\n");
    let (dir, result) = link_inputs("shared", &[minimal.clone()], &[], None, true);
    let error = result.expect_err("--shared must fail");
    assert!(error.contains("DLL"), "{error}");
    let _ = fs::remove_dir_all(dir);

    // ELF input is rejected by the PE path.
    let elf = asm::assemble(
        ".text\n.globl _start\n_start:\n    ret\n",
        ObjectFormat::Elf64,
    )
    .expect("assemble ELF")
    .write()
    .expect("write ELF");
    let (dir, result) = link_inputs("elf", &[elf], &[], None, false);
    let error = result.expect_err("ELF input must fail");
    assert!(error.contains("COFF x64 objects only"), "{error}");
    let _ = fs::remove_dir_all(dir);

    // Debug sections are not carried into PE output yet.
    let debug = object(
        ".text\n.globl _start\n.type _start, @function\n_start:\n    ret\n.section .debug_info\n.byte 1\n",
    );
    let (dir, result) = link_inputs("debug", &[debug], &[], None, false);
    let error = result.expect_err("debug section must fail");
    assert!(error.contains("not supported in PE output"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn windows_host_runs_minimal_pe() {
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        eprintln!("skipping: PE runtime verification requires a Windows x86-64 host");
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let source = r#"
.text
.globl _start
.type _start, @function
_start:
    subq $40, %rsp
    movl $0, %ecx
    call ExitProcess
    addq $40, %rsp
    ret
"#;
        let (dir, result) = link_inputs("run", &[object(source)], &[], None, false);
        let (_bytes, summary) = result.expect("link runnable PE");
        assert_eq!(summary.dynamic_imports, vec!["ExitProcess".to_string()]);
        let executable = dir.join("app.exe");
        let status = std::process::Command::new(&executable)
            .status()
            .expect("run PE on Windows");
        assert_eq!(status.code(), Some(0), "PE exited with {status:?}");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn cli_links_pe_target() {
    let dir = temp_dir("cli");
    let object_path = dir.join("main.obj");
    fs::write(
        &object_path,
        object(
            ".text\n.globl _start\n.type _start, @function\n_start:\n    subq $40, %rsp\n    movl $0, %ecx\n    call ExitProcess\n    addq $40, %rsp\n    ret\n",
        ),
    )
    .expect("write object");
    let executable = dir.join("app.exe");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("link")
        .arg("--target")
        .arg(TARGET)
        .arg("-o")
        .arg(&executable)
        .arg(&object_path)
        .output()
        .expect("run tessc link");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&executable).expect("read PE");
    assert_eq!(&bytes[0..2], b"MZ");
    assert_eq!(&bytes[0x40..0x44], b"PE\0\0");

    // On a Windows host the default target is already `x86_64-pc-windows-msvc`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let default_exe = dir.join("app-default.exe");
        let default = std::process::Command::new(env!("CARGO_BIN_EXE_tessc"))
            .arg("link")
            .arg("-o")
            .arg(&default_exe)
            .arg(&object_path)
            .output()
            .expect("run tessc link with the default target");
        assert!(
            default.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&default.stdout),
            String::from_utf8_lossy(&default.stderr)
        );
        assert_eq!(
            &fs::read(&default_exe).expect("read default PE")[0..2],
            b"MZ"
        );
    }

    // `--shared` is rejected by the PE path with exit code 2.
    let shared = std::process::Command::new(env!("CARGO_BIN_EXE_tessc"))
        .arg("link")
        .arg("--target")
        .arg(TARGET)
        .arg("--shared")
        .arg("-o")
        .arg(dir.join("app.dll"))
        .arg(&object_path)
        .output()
        .expect("run tessc link --shared");
    assert_eq!(shared.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&shared.stderr).contains("DLL"),
        "{}",
        String::from_utf8_lossy(&shared.stderr)
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn entry_symbol_can_be_overridden() {
    let source = r#"
.text
.globl start_here
.type start_here, @function
start_here:
    subq $40, %rsp
    movl $0, %ecx
    call ExitProcess
    addq $40, %rsp
    ret
"#;
    let (dir, result) = link_inputs("entry", &[object(source)], &[], Some("start_here"), false);
    let (bytes, summary) = result.expect("link with --entry");
    assert_eq!(summary.entry, "start_here");
    let pe = Pe::parse(&bytes);
    assert_ne!(pe.entry_rva, 0);
    let _ = fs::remove_dir_all(dir);
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
