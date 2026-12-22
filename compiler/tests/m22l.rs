//! M22L integration tests: self-hosted Windows resources.
//!
//! Compiles `compiler-tess/resources/tess.rc` with `tessrc::res`, links the
//! resulting COFF `.rsrc` object into a PE32+ image with the self-hosted
//! linker, and reads the resource directory, icon group and `VS_VERSIONINFO`
//! back with a small in-test reader.

#![cfg(target_arch = "x86_64")]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::asm;
use tessrc::link::{self, LinkOptions};
use tessrc::obj::{ObjectFile, ObjectFormat, SectionKind};
use tessrc::res;

const TARGET: &str = "x86_64-pc-windows-msvc";
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;

/// `FILEVERSION`/`PRODUCTVERSION` in `compiler-tess/resources/tess.rc` must
/// track the crate version.
fn package_version_quad() -> (u32, u32, u32, u32) {
    let mut parts = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|part| part.parse::<u32>().expect("numeric version segment"));
    (
        parts.next().expect("major"),
        parts.next().expect("minor"),
        parts.next().expect("patch"),
        0,
    )
}

fn package_version_string() -> String {
    format!("{}.0", env!("CARGO_PKG_VERSION"))
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[link(name = "version")]
extern "system" {
    fn GetFileVersionInfoSizeW(filename: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(filename: *const u16, handle: u32, length: u32, data: *mut u8) -> i32;
    fn VerQueryValueW(
        data: *const u8,
        sub_block: *const u16,
        out: *mut *mut u8,
        out_length: *mut u32,
    ) -> i32;
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22l-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn resource_script() -> PathBuf {
    manifest_dir().join("../compiler-tess/resources/tess.rc")
}

fn icon_path() -> PathBuf {
    manifest_dir().join("../design/icon/tess.ico")
}

fn compile_repository_resources() -> Vec<u8> {
    let script = resource_script();
    let text = fs::read_to_string(&script).expect("read tess.rc");
    let directories = vec![
        manifest_dir(),
        manifest_dir().join("../compiler-tess/resources"),
    ];
    res::compile_script(&text, "tess.rc", &directories)
        .expect("compile resources")
        .write()
        .expect("write object")
}

fn icon_count() -> usize {
    let bytes = fs::read(icon_path()).expect("read icon");
    u16::from_le_bytes([bytes[4], bytes[5]]) as usize
}

fn program_object() -> Vec<u8> {
    asm::assemble(
        ".text\n.globl _start\n.type _start, @function\n_start:\n    subq $40, %rsp\n    movl $0, %ecx\n    call ExitProcess\n    addq $40, %rsp\n    ret\n",
        ObjectFormat::CoffX64,
    )
    .expect("assemble program")
    .write()
    .expect("write program object")
}

fn link_objects(label: &str, objects: &[Vec<u8>]) -> (PathBuf, Vec<u8>) {
    let dir = temp_dir(label);
    let mut inputs = Vec::new();
    for (index, data) in objects.iter().enumerate() {
        let path = dir.join(format!("obj{index}.obj"));
        fs::write(&path, data).expect("write object");
        inputs.push(path);
    }
    let output = dir.join("app.exe");
    link::link(&LinkOptions {
        inputs,
        output: output.clone(),
        target: TARGET.to_string(),
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: Vec::new(),})
    .expect("link PE image");
    let bytes = fs::read(&output).expect("read PE image");
    (dir, bytes)
}

// ---------------------------------------------------------------------------
// PE and resource readers
// ---------------------------------------------------------------------------

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("u16 in range"))
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("u32 in range"))
}

struct PeSection {
    name: String,
    virtual_size: u32,
    rva: u32,
    raw_size: u32,
    raw_offset: u32,
}

struct Pe {
    bytes: Vec<u8>,
    directories: Vec<(u32, u32)>,
    sections: Vec<PeSection>,
}

impl Pe {
    fn parse(bytes: Vec<u8>) -> Self {
        assert_eq!(&bytes[0..2], b"MZ");
        let pe_offset = read_u32(&bytes, 0x3c) as usize;
        assert_eq!(&bytes[pe_offset..pe_offset + 4], b"PE\0\0");
        let section_count = read_u16(&bytes, pe_offset + 6) as usize;
        let optional_size = read_u16(&bytes, pe_offset + 20) as usize;
        let optional = pe_offset + 24;
        assert_eq!(read_u16(&bytes, optional), 0x20b, "PE32+ optional header");
        let mut directories = Vec::new();
        for index in 0..16 {
            directories.push((
                read_u32(&bytes, optional + 112 + index * 8),
                read_u32(&bytes, optional + 116 + index * 8),
            ));
        }
        let table = optional + optional_size;
        let mut sections = Vec::new();
        for index in 0..section_count {
            let at = table + index * 40;
            let raw_name = &bytes[at..at + 8];
            let end = raw_name.iter().position(|byte| *byte == 0).unwrap_or(8);
            sections.push(PeSection {
                name: String::from_utf8_lossy(&raw_name[..end]).into_owned(),
                virtual_size: read_u32(&bytes, at + 8),
                rva: read_u32(&bytes, at + 12),
                raw_size: read_u32(&bytes, at + 16),
                raw_offset: read_u32(&bytes, at + 20),
            });
        }
        Self {
            bytes,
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
}

#[derive(Debug, Clone, Copy)]
struct DataEntry {
    rva: u32,
    size: u32,
}

struct ResourceTree {
    types: Vec<(u32, Vec<(u32, Vec<(u32, DataEntry)>)>)>,
}

impl ResourceTree {
    fn read(pe: &Pe) -> Self {
        let (directory_rva, directory_size) = pe.directories[2];
        assert_ne!(directory_rva, 0, "resource directory present");
        assert!(directory_size > 0);
        let section = pe.section(".rsrc").expect("`.rsrc` section");
        assert_eq!(
            section.rva, directory_rva,
            "directory RVA equals section RVA"
        );
        let base = section.raw_offset as usize;
        let mut types = Vec::new();
        for (type_id, type_target) in read_directory(pe, base, 0) {
            assert!(
                type_target & 0x8000_0000 != 0,
                "type points at a subdirectory"
            );
            let mut names = Vec::new();
            for (name_id, name_target) in
                read_directory(pe, base, (type_target & 0x7fff_ffff) as usize)
            {
                assert!(
                    name_target & 0x8000_0000 != 0,
                    "name points at a subdirectory"
                );
                let mut languages = Vec::new();
                for (language, data_target) in
                    read_directory(pe, base, (name_target & 0x7fff_ffff) as usize)
                {
                    assert!(data_target & 0x8000_0000 == 0, "language points at data");
                    let at = base + data_target as usize;
                    let rva = read_u32(&pe.bytes, at);
                    let size = read_u32(&pe.bytes, at + 4);
                    assert_eq!(read_u32(&pe.bytes, at + 8), 0, "CodePage");
                    assert_eq!(read_u32(&pe.bytes, at + 12), 0, "Reserved");
                    assert!(
                        rva >= section.rva
                            && rva + size
                                <= section.rva + section.virtual_size.max(section.raw_size),
                        "data entry lies inside .rsrc"
                    );
                    languages.push((language, DataEntry { rva, size }));
                }
                names.push((name_id, languages));
            }
            types.push((type_id, names));
        }
        Self { types }
    }

    fn data(&self, pe: &Pe, type_id: u32, name_id: u32) -> Vec<u8> {
        let (_, names) = self
            .types
            .iter()
            .find(|(id, _)| *id == type_id)
            .unwrap_or_else(|| panic!("resource type {type_id}"));
        let (_, languages) = names
            .iter()
            .find(|(id, _)| *id == name_id)
            .unwrap_or_else(|| panic!("resource name {name_id} in type {type_id}"));
        let (_, entry) = languages
            .iter()
            .find(|(language, _)| *language == 0x409)
            .expect("US English language entry");
        let offset = pe.rva_to_offset(entry.rva).expect("data RVA maps");
        pe.bytes[offset..offset + entry.size as usize].to_vec()
    }
}

fn read_directory(pe: &Pe, base: usize, offset: usize) -> Vec<(u32, u32)> {
    let at = base + offset;
    let named = read_u16(&pe.bytes, at + 12) as usize;
    let ids = read_u16(&pe.bytes, at + 14) as usize;
    let mut entries = Vec::new();
    for index in 0..(named + ids) {
        let entry = at + 16 + index * 8;
        entries.push((read_u32(&pe.bytes, entry), read_u32(&pe.bytes, entry + 4)));
    }
    entries
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

fn read_utf16(bytes: &[u8], at: usize) -> (String, usize) {
    let mut units = Vec::new();
    let mut cursor = at;
    loop {
        let unit = read_u16(bytes, cursor);
        cursor += 2;
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    (String::from_utf16_lossy(&units), cursor - at)
}

#[derive(Debug)]
struct VersionBlock {
    start: usize,
    length: usize,
    value_length: u16,
    value_type: u16,
    key: String,
    value_at: usize,
    children_at: usize,
}

fn parse_version_block(data: &[u8], at: usize) -> VersionBlock {
    let length = read_u16(data, at) as usize;
    let value_length = read_u16(data, at + 2);
    let value_type = read_u16(data, at + 4);
    let (key, key_bytes) = read_utf16(data, at + 6);
    let value_at = align4(at + 6 + key_bytes);
    let value_bytes = if value_type == 1 {
        value_length as usize * 2
    } else {
        value_length as usize
    };
    VersionBlock {
        start: at,
        length,
        value_length,
        value_type,
        key,
        value_at,
        children_at: align4(value_at + value_bytes),
    }
}

fn child_blocks(data: &[u8], parent: &VersionBlock) -> Vec<VersionBlock> {
    let mut children = Vec::new();
    let mut cursor = parent.children_at;
    let end = parent.start + parent.length;
    while cursor + 6 <= end {
        let block = parse_version_block(data, cursor);
        if block.length == 0 {
            break;
        }
        cursor = block.start + block.length;
        children.push(block);
    }
    children
}

fn string_value(data: &[u8], block: &VersionBlock) -> String {
    let units = (block.value_length as usize).saturating_sub(1);
    let mut text = String::new();
    for index in 0..units {
        let unit = read_u16(data, block.value_at + index * 2);
        text.push(char::from_u32(unit as u32).unwrap_or('\u{fffd}'));
    }
    text
}

fn find_version_string(data: &[u8], name: &str) -> Option<String> {
    let root = parse_version_block(data, 0);
    for child in child_blocks(data, &root) {
        if child.key != "StringFileInfo" {
            continue;
        }
        for table in child_blocks(data, &child) {
            for value in child_blocks(data, &table) {
                if value.key == name {
                    return Some(string_value(data, &value));
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn compiles_repository_script_deterministically() {
    let first = compile_repository_resources();
    let second = compile_repository_resources();
    assert_eq!(first, second, "resource objects are byte-identical");

    let object = ObjectFile::parse(&first).expect("parse COFF object");
    assert_eq!(object.format, ObjectFormat::CoffX64);
    let section = object
        .sections
        .iter()
        .find(|section| section.kind == SectionKind::Resource)
        .expect("`.rsrc` section");
    assert_eq!(section.name, ".rsrc");
    assert!(!section.data.is_empty());
    assert_eq!(
        section.relocs.len(),
        icon_count() + 2,
        "one relocation per icon image, group icon and version"
    );
    assert!(
        section.relocs.iter().all(|reloc| reloc.symbol == ".rsrc"),
        "resource RVAs reference the `.rsrc` section symbol"
    );
}

#[test]
fn links_resources_into_pe() {
    let (_dir, image) = link_objects("link", &[program_object(), compile_repository_resources()]);
    let pe = Pe::parse(image);
    assert_ne!(
        pe.directories[2],
        (0, 0),
        "resource data directory is populated"
    );
    let tree = ResourceTree::read(&pe);
    let type_ids: Vec<u32> = tree.types.iter().map(|(id, _)| *id).collect();
    assert_eq!(type_ids, vec![RT_ICON, RT_GROUP_ICON, RT_VERSION]);

    let icons = &tree.types[0].1;
    assert_eq!(icons.len(), icon_count(), "one RT_ICON per ICO image");
    let expected_ids: Vec<u32> = (1..=icon_count() as u32).collect();
    assert_eq!(
        icons.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        expected_ids
    );

    let group = tree.data(&pe, RT_GROUP_ICON, 1);
    assert_eq!(read_u16(&group, 0), 0);
    assert_eq!(read_u16(&group, 2), 1);
    assert_eq!(read_u16(&group, 4) as usize, icon_count());
    for (index, id) in expected_ids.iter().enumerate() {
        let entry = 6 + index * 14;
        assert_eq!(read_u16(&group, entry + 12) as u32, *id);
        let icon = tree.data(&pe, RT_ICON, *id);
        assert_eq!(
            read_u32(&group, entry + 8) as usize,
            icon.len(),
            "group entry size matches the icon image"
        );
    }

    let version = tree.data(&pe, RT_VERSION, 1);
    let root = parse_version_block(&version, 0);
    assert_eq!(root.length, version.len());
    assert_eq!(root.value_length, 52);
    assert_eq!(root.value_type, 0);
    assert_eq!(root.key, "VS_VERSION_INFO");
    let signature = read_u32(&version, root.value_at);
    assert_eq!(signature, 0xFEEF_04BD);
    let file_ms = read_u32(&version, root.value_at + 8);
    let file_ls = read_u32(&version, root.value_at + 12);
    assert_eq!(
        (
            file_ms >> 16,
            file_ms & 0xffff,
            file_ls >> 16,
            file_ls & 0xffff
        ),
        package_version_quad()
    );
    assert_eq!(
        find_version_string(&version, "FileVersion").as_deref(),
        Some(package_version_string().as_str())
    );
    assert_eq!(
        find_version_string(&version, "ProductName").as_deref(),
        Some("Tess Language")
    );
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn windows_loader_reads_the_version_resource() {
    use std::os::windows::ffi::OsStrExt;

    let (dir, _image) = link_objects(
        "win-version",
        &[program_object(), compile_repository_resources()],
    );
    let executable = dir.join("app.exe");
    let path: Vec<u16> = executable
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let sub_block: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut handle);
        assert!(size > 0, "Windows sees the VERSIONINFO resource");
        let mut data = vec![0u8; size as usize];
        assert_ne!(
            GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr()),
            0,
            "GetFileVersionInfoW succeeds"
        );
        let mut value: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        assert_ne!(
            VerQueryValueW(data.as_ptr(), sub_block.as_ptr(), &mut value, &mut length),
            0,
            "VS_FIXEDFILEINFO is queryable"
        );
        assert!(length >= 52, "fixed file info is complete");
        let fixed = std::slice::from_raw_parts(value, length as usize);
        assert_eq!(read_u32(fixed, 0), 0xFEEF_04BD);
        let ms = read_u32(fixed, 8);
        let ls = read_u32(fixed, 12);
        assert_eq!(
            (ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff),
            package_version_quad()
        );

        let string_block: Vec<u16> = "\\StringFileInfo\\040904b0\\FileVersion"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut text_ptr: *mut u8 = std::ptr::null_mut();
        let mut text_length = 0u32;
        assert_ne!(
            VerQueryValueW(
                data.as_ptr(),
                string_block.as_ptr(),
                &mut text_ptr,
                &mut text_length
            ),
            0,
            "FileVersion string is queryable"
        );
        let units: Vec<u16> = (0..text_length as usize)
            .map(|index| {
                let at = text_ptr.add(index * 2);
                u16::from_le_bytes([*at, *at.add(1)])
            })
            .collect();
        let text = String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string();
        assert_eq!(text, package_version_string());
    }

    let status = std::process::Command::new(&executable)
        .status()
        .expect("run resource-bearing PE on Windows");
    assert_eq!(
        status.code(),
        Some(0),
        "PE with resources exits 0: {status:?}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn pe_without_resources_keeps_directory_empty() {
    let (_dir, image) = link_objects("plain", &[program_object()]);
    let pe = Pe::parse(image);
    assert_eq!(pe.directories[2], (0, 0));
    assert!(pe.section(".rsrc").is_none());
}

#[test]
fn rejects_unsupported_resource_types() {
    let error = res::compile_script("1 DIALOG 0, 0, 100, 50\n", "bad.rc", &[])
        .expect_err("unknown type is rejected");
    assert!(error.contains("unsupported resource type"), "{error}");
}

#[test]
fn rejects_missing_icon_files() {
    let error = res::compile_script("1 ICON \"missing.ico\"\n", "bad.rc", &[])
        .expect_err("missing icon is rejected");
    assert!(error.contains("icon file not found"), "{error}");
}

#[test]
fn rejects_malformed_icons() {
    let dir = temp_dir("bad-icon");
    fs::write(dir.join("bad.ico"), [0u8, 0, 1, 0, 0, 0]).expect("write icon");
    let error = res::compile_script("1 ICON \"bad.ico\"\n", "bad.rc", &[dir.clone()])
        .expect_err("malformed icon is rejected");
    assert!(error.contains("malformed icon"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn rejects_empty_scripts() {
    let error =
        res::compile_script("// nothing here\n", "empty.rc", &[]).expect_err("empty script");
    assert!(error.contains("no resources found"), "{error}");
}

#[test]
fn tess_res_cli_compiles_repository_script() {
    let dir = temp_dir("cli");
    let output = dir.join("tess.obj");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tess-res"))
        .arg(&resource_script())
        .arg("-o")
        .arg(&output)
        .output()
        .expect("run tess-res");
    assert!(
        result.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("emitted"));
    let object = ObjectFile::parse(&fs::read(&output).expect("read object")).expect("parse");
    assert!(object
        .sections
        .iter()
        .any(|section| section.kind == SectionKind::Resource));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn tessrc_res_subcommand_matches_tess_res() {
    let dir = temp_dir("tessrc-res");
    let output = dir.join("tess.obj");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("res")
        .arg(&resource_script())
        .arg("-o")
        .arg(&output)
        .output()
        .expect("run tessrc res");
    assert!(
        result.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read(&output).expect("read tessrc res object"),
        compile_repository_resources()
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn tess_res_without_input_fails() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tess-res"))
        .output()
        .expect("run tess-res");
    assert_eq!(result.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("tess-res: error:"),
        "stderr={}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// M24 第八切片: `tessrc build --link-object` merges a `tessrc res` object into
/// the PE image and runs; raw `--link-arg` stays rejected with `E4020`.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn tessrc_build_merges_resource_object_via_link_object() {
    let dir = temp_dir("cli-link-object");
    let resource = dir.join("tess.obj");
    let compiled = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .current_dir(manifest_dir().join("../compiler-tess"))
        .arg("res")
        .arg(&resource_script())
        .arg("-o")
        .arg(&resource)
        .output()
        .expect("run tessrc res");
    assert!(
        compiled.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );

    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    print(\"resource-ok\\n\");\n    return;\n}\n",
    )
    .expect("write source");

    let executable = dir.join("app.exe");
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--link-object")
        .arg(&resource)
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .output()
        .expect("run tessrc build");
    assert!(
        built.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );

    let pe = Pe::parse(fs::read(&executable).expect("read executable"));
    assert_ne!(
        pe.directories[2],
        (0, 0),
        "resource data directory is populated"
    );
    let tree = ResourceTree::read(&pe);
    let type_ids: Vec<u32> = tree.types.iter().map(|(id, _)| *id).collect();
    assert_eq!(type_ids, vec![RT_ICON, RT_GROUP_ICON, RT_VERSION]);

    let run = std::process::Command::new(&executable)
        .output()
        .expect("run built executable");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "resource-ok\n");

    let rejected = std::process::Command::new(env!("CARGO_BIN_EXE_tessrc"))
        .arg("build")
        .arg("--link-arg")
        .arg(&resource)
        .arg("-o")
        .arg(dir.join("rejected.exe"))
        .arg(&source)
        .output()
        .expect("run tessrc build --link-arg");
    assert_eq!(rejected.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("E4020"),
        "stderr={}",
        String::from_utf8_lossy(&rejected.stderr)
    );

    let _ = fs::remove_dir_all(dir);
}
