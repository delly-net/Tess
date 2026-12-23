//! Self-hosted PE32+ linker (v0.5 M22J/M22K/M22L).
//!
//! `tess-link` consumes COFF x64 objects and COFF/GNU archives, resolves global
//! symbols (pulling archive members on demand), applies the relocation kinds
//! emitted by the M20 assembler and writes a PE32+ console executable or DLL.
//!
//! Undefined symbols are resolved against the `kernel32.dll` allowlist in
//! `runtime/platform/windows/kernel32.imports`: an import directory, ILT, IAT,
//! hint/name table and `jmp qword ptr [rip+disp32]` thunks are emitted. Other
//! undefined symbols fail the link. `.pdata`/`.xdata` unwind data is merged and
//! published through the exception directory, and absolute 64-bit sites are
//! recorded in `.reloc` as `IMAGE_REL_BASED_DIR64` blocks.
//!
//! `--shared` writes a PE32+ DLL (`IMAGE_FILE_DLL`) with an `.edata` export
//! directory: name-sorted exports from command-line input objects plus the
//! explicit `LinkOptions.exports` allowlist pulled from archives. DLLs have no
//! default entry point; an explicit `--entry` symbol is still resolved.
//!
//! M22L merges input `.rsrc` sections and publishes the resource data
//! directory (index 2); without resource inputs the directory stays zero and
//! no `.rsrc` section is emitted, so existing images are byte-identical.
//!
//! M22T merges `.debug_*` input sections into discardable output sections and
//! writes their long names through a trailing COFF string table, so Windows
//! images carry DWARF debug information directly (no PDB). Windows unwinding
//! uses `.pdata`/`.xdata`; `.eh_frame` input still fails closed.
//!
//! M23D fifth slice raises the PE32+ stack reserve from the 1 MiB Windows
//! default to 8 MiB (`STACK_RESERVE`): the self-hosted compiler's recursive
//! parser/MIR lowering overflowed 1 MiB on its own module graph.
//!
//! Scope: Windows x64 PE executables and DLLs. `.eh_frame` input, ELF inputs
//! and non-allowlisted imports fail closed; no system linker, `clang`, `ld` or
//! `link.exe` is invoked.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::obj::archive::{read_coff_archive, ArchiveMember};
use crate::obj::{ObjectFile, ObjectFormat, RelocKind, SectionKind};

use super::{ImportAllow, LinkOptions, LinkSummary};

const HOST_TARGET: &str = "x86_64-pc-windows-msvc";
const IMAGE_BASE: u64 = 0x1_4000_0000;
const SECTION_ALIGN: u64 = 0x1000;
const FILE_ALIGN: u64 = 0x200;
const OPTIONAL_HEADER_SIZE: usize = 240;
/// Main-thread stack reserve for PE32+ images (v0.5 M23D fifth slice).
///
/// Windows defaults to 1 MiB; the self-hosted compiler's recursive parser and
/// MIR lowering overflow that for its own module graph and die with a silent
/// exit 127. Eight MiB matches the Linux default stack and lets stage1 build
/// stage2/stage3 on Windows.
///
/// The commit stays at the Windows default one page (v0.5 M23D seventh slice):
/// the Win64 backend now emits a `__chkstk`-style probe loop in every function
/// prologue whose frame exceeds one page, so the first touch of a large frame
/// commits each guard page in turn. The eighth-megabyte commit introduced by
/// M23C thirtieth slice as a workaround is retired.
const STACK_RESERVE: u64 = 0x80_0000;
const STACK_COMMIT: u64 = 0x1000;
const NUMBER_OF_DIRECTORIES: usize = 16;
const IMPORT_DLL: &str = "kernel32.dll";

/// Import allowlist mirrored from `runtime/platform/windows/kernel32.imports`.
const KERNEL32_IMPORTS: &[&str] = &[
    "CloseHandle",
    "CreateFileW",
    "CreatePipe",
    "CreateProcessW",
    "DeleteFileW",
    "ExitProcess",
    "FindClose",
    "FindFirstFileW",
    "FindNextFileW",
    "FormatMessageW",
    "FreeLibrary",
    "GetCommandLineA",
    "GetCommandLineW",
    "GetConsoleMode",
    "GetEnvironmentStringsW",
    "GetEnvironmentVariableW",
    "GetExitCodeProcess",
    "GetFileAttributesW",
    "GetFileSizeEx",
    "GetFileType",
    "GetLastError",
    "GetModuleHandleW",
    "GetProcAddress",
    "GetStdHandle",
    "GetSystemTimeAsFileTime",
    "GetTickCount64",
    "HeapAlloc",
    "HeapFree",
    "LoadLibraryW",
    "MultiByteToWideChar",
    "PeekNamedPipe",
    "ReadFile",
    "RemoveDirectoryW",
    "SetFilePointerEx",
    "SetHandleInformation",
    "Sleep",
    "VirtualAlloc",
    "VirtualFree",
    "WaitForSingleObject",
    "WideCharToMultiByte",
    "WriteConsoleW",
    "WriteFile",
];

const SCN_CNT_CODE: u32 = 0x0000_0020;
const SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
const SCN_CNT_UNINITIALIZED_DATA: u32 = 0x0000_0080;
const SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const SCN_MEM_READ: u32 = 0x4000_0000;
const SCN_MEM_WRITE: u32 = 0x8000_0000;
const SCN_ALIGN_2: u32 = 0x0020_0000;
const SCN_ALIGN_4: u32 = 0x0030_0000;
const SCN_ALIGN_8: u32 = 0x0040_0000;
const SCN_ALIGN_16: u32 = 0x0050_0000;

const IMAGE_FILE_RELOCS_STRIPPED: u16 = 0x0001;
const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
const IMAGE_FILE_LARGE_ADDRESS_AWARE: u16 = 0x0020;
const IMAGE_FILE_DLL: u16 = 0x2000;
const IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA: u16 = 0x0020;
const IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE: u16 = 0x0040;
const IMAGE_DLLCHARACTERISTICS_NX_COMPAT: u16 = 0x0100;
const IMAGE_DLLCHARACTERISTICS_TERMINAL_SERVER_AWARE: u16 = 0x8000;

const IMAGE_REL_BASED_HIGHLOW: u16 = 3;
const IMAGE_REL_BASED_DIR64: u16 = 10;

struct LoadedObject {
    origin: String,
    object: ObjectFile,
}

struct ArchiveGroup {
    path: PathBuf,
    members: Vec<ArchiveMemberObject>,
}

struct ArchiveMemberObject {
    name: String,
    object: ObjectFile,
    included: bool,
}

#[derive(Debug, Clone, Copy)]
struct SymbolLocation {
    object: usize,
    section: usize,
    value: u64,
}

#[derive(Debug, Clone)]
struct OutSection {
    name: String,
    data: Vec<u8>,
    align: u64,
    characteristics: u32,
    is_bss: bool,
    rva: u64,
    raw_offset: u64,
    raw_size: u64,
    virtual_size: u64,
}

impl OutSection {
    fn new(name: impl Into<String>, characteristics: u32) -> Self {
        Self {
            name: name.into(),
            data: Vec::new(),
            align: 1,
            characteristics,
            is_bss: false,
            rva: 0,
            raw_offset: 0,
            raw_size: 0,
            virtual_size: 0,
        }
    }
}

struct IdataDllLayout {
    name: String,
    name_offset: u64,
    ilt_offset: u64,
    iat_offset: u64,
    symbols: Vec<String>,
    hint_offsets: Vec<u64>,
}

struct IdataLayout {
    size: u64,
    dlls: Vec<IdataDllLayout>,
    iat_offset: u64,
    iat_size: u64,
    /// Per-import IAT slot offsets relative to the start of the IAT area, in
    /// the same flat order as `imports` (DLL name order, then symbol order).
    iat_slot_offsets: Vec<u64>,
}

impl IdataLayout {
    /// Lay out one import descriptor per DLL: descriptors, per-DLL ILT blocks,
    /// per-DLL IAT blocks, hint/name entries and DLL name strings. A single
    /// DLL keeps the exact pre-v0.6.2 layout (descriptor, ILT, IAT, hints,
    /// DLL name).
    fn new(dlls: &[(String, Vec<String>)]) -> Self {
        let descriptor_size = 20 * (dlls.len() as u64 + 1);
        let mut cursor = align_up(descriptor_size, 8);
        let mut ilt_offsets = Vec::with_capacity(dlls.len());
        for (_, symbols) in dlls {
            ilt_offsets.push(cursor);
            cursor += 8 * (symbols.len() as u64 + 1);
        }
        let iat_offset = cursor;
        let mut iat_offsets = Vec::with_capacity(dlls.len());
        for (_, symbols) in dlls {
            iat_offsets.push(cursor);
            cursor += 8 * (symbols.len() as u64 + 1);
        }
        let iat_size = cursor - iat_offset;
        let mut hint_offsets_per_dll: Vec<Vec<u64>> = Vec::with_capacity(dlls.len());
        for (_, symbols) in dlls {
            let mut hint_offsets = Vec::with_capacity(symbols.len());
            for name in symbols {
                cursor = align_up(cursor, 2);
                hint_offsets.push(cursor);
                cursor += 2 + name.len() as u64 + 1;
            }
            hint_offsets_per_dll.push(hint_offsets);
        }
        let mut dlls_layout = Vec::with_capacity(dlls.len());
        let mut iat_slot_offsets = Vec::new();
        for (index, (name, symbols)) in dlls.iter().enumerate() {
            cursor = align_up(cursor, 2);
            let name_offset = cursor;
            cursor += name.len() as u64 + 1;
            for slot in 0..symbols.len() as u64 {
                iat_slot_offsets.push((iat_offsets[index] - iat_offset) + 8 * slot);
            }
            dlls_layout.push(IdataDllLayout {
                name: name.clone(),
                name_offset,
                ilt_offset: ilt_offsets[index],
                iat_offset: iat_offsets[index],
                symbols: symbols.clone(),
                hint_offsets: hint_offsets_per_dll[index].clone(),
            });
        }
        Self {
            size: align_up(cursor, 8),
            dlls: dlls_layout,
            iat_offset,
            iat_size,
            iat_slot_offsets,
        }
    }
}

/// Layout of the `.edata` export directory (M22K).
struct ExportLayout {
    size: u64,
    eat_offset: u64,
    names_offset: u64,
    ordinals_offset: u64,
    /// Name-string offsets, in the same order as the (name-sorted) EAT.
    name_offsets: Vec<u64>,
    dll_name_offset: u64,
}

impl ExportLayout {
    fn new(exports: &[String], dll_name: &str) -> Self {
        let count = exports.len() as u64;
        let eat_offset = align_up(40, 4);
        let names_offset = eat_offset + 4 * count;
        let ordinals_offset = names_offset + 4 * count;
        let mut cursor = ordinals_offset + 2 * count;
        let mut name_offsets = Vec::with_capacity(exports.len());
        for name in exports {
            cursor = align_up(cursor, 2);
            name_offsets.push(cursor);
            cursor += name.len() as u64 + 1;
        }
        cursor = align_up(cursor, 2);
        let dll_name_offset = cursor;
        cursor += dll_name.len() as u64 + 1;
        Self {
            size: align_up(cursor, 4),
            eat_offset,
            names_offset,
            ordinals_offset,
            name_offsets,
            dll_name_offset,
        }
    }
}

enum Resolved {
    Defined { va: u64, section_offset: u64 },
    Import { va: u64, direct: bool },
}

struct ResolveCtx<'a> {
    loaded: &'a [LoadedObject],
    placements: &'a [Vec<Option<(usize, u64)>>],
    outputs: &'a [OutSection],
    defined: &'a BTreeMap<String, SymbolLocation>,
    import_index: &'a BTreeMap<String, usize>,
    iat_rva: u64,
    iat_slot_offsets: &'a [u64],
    text_rva: u64,
    thunk_offsets: &'a [u64],
}

impl ResolveCtx<'_> {
    fn resolve(&self, name: &str, object_index: usize) -> Option<Resolved> {
        // Object-local symbols (including `.LxdataN`) win over globals.
        if let Some(symbol) = self.loaded[object_index]
            .object
            .symbols
            .iter()
            .find(|symbol| symbol.name == name && symbol.section.is_some())
        {
            let section = symbol.section?;
            let (out_index, offset) = self.placements[object_index][section]?;
            let va = IMAGE_BASE + self.outputs[out_index].rva + offset + symbol.value;
            return Some(Resolved::Defined {
                va,
                // `SECREL` is relative to the merged output section, so add
                // the input section's placement offset (v0.5 M22W).
                section_offset: offset + symbol.value,
            });
        }
        if let Some(location) = self.defined.get(name) {
            let (out_index, offset) = self.placements[location.object][location.section]?;
            let va = IMAGE_BASE + self.outputs[out_index].rva + offset + location.value;
            return Some(Resolved::Defined {
                va,
                section_offset: offset + location.value,
            });
        }
        let key = name.strip_prefix("__imp_").unwrap_or(name);
        let index = *self.import_index.get(key)?;
        if name.starts_with("__imp_") {
            Some(Resolved::Import {
                va: IMAGE_BASE + self.iat_rva + self.iat_slot_offsets[index],
                direct: false,
            })
        } else {
            Some(Resolved::Import {
                va: IMAGE_BASE + self.text_rva + self.thunk_offsets[index],
                direct: true,
            })
        }
    }
}

/// Link the configured COFF inputs into a PE32+ console executable or DLL.
pub fn link(options: &LinkOptions) -> Result<LinkSummary, String> {
    validate_target(&options.target)?;
    if options.inputs.is_empty() {
        return Err("no input files".to_string());
    }

    let mut inputs: Vec<PathBuf> = options.inputs.clone();
    inputs.sort();
    inputs.dedup();

    let mut loaded: Vec<LoadedObject> = Vec::new();
    let mut archives: Vec<ArchiveGroup> = Vec::new();
    for path in &inputs {
        let bytes =
            fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if bytes.starts_with(b"!<arch>\n") {
            let mut members: Vec<ArchiveMemberObject> = read_coff_archive(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?
                .into_iter()
                .map(|member| parse_archive_member(path, member))
                .collect::<Result<Vec<_>, _>>()?;
            members.sort_by(|left, right| left.name.cmp(&right.name));
            archives.push(ArchiveGroup {
                path: path.clone(),
                members,
            });
        } else {
            let object = ObjectFile::parse(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            require_coff(&object, path)?;
            loaded.push(LoadedObject {
                origin: path.display().to_string(),
                object,
            });
        }
    }

    // Objects listed on the command line are candidates for export; archive
    // members pulled below stay internal to the link.
    let input_object_count = loaded.len();
    let mut defined: BTreeMap<String, SymbolLocation> = BTreeMap::new();
    for index in 0..loaded.len() {
        define_object_symbols(
            &loaded[index].origin,
            index,
            &loaded[index].object,
            &mut defined,
        )?;
    }

    let entry: Option<String> = if options.shared {
        options.entry.clone()
    } else {
        Some(
            options
                .entry
                .clone()
                .unwrap_or_else(|| "_start".to_string()),
        )
    };

    let mut requested_exports: Vec<String> = options.exports.clone();
    requested_exports.sort();
    requested_exports.dedup();

    // Pull archive members until every referenced symbol that the archive can
    // define has been included. DLL exports requested explicitly are pulled
    // too, so runtime ABI helpers can be exported without exposing the rest of
    // the archive.
    loop {
        let mut needed = collect_needed(entry.as_deref(), &loaded);
        if options.shared {
            needed.extend(requested_exports.iter().cloned());
        }
        let mut pulled = false;
        for name in needed {
            if defined.contains_key(&name) {
                continue;
            }
            if let Some((group_index, member_index)) = find_archive_definition(&archives, &name) {
                let member_path = archives[group_index].path.clone();
                let member_name = archives[group_index].members[member_index].name.clone();
                let member = &mut archives[group_index].members[member_index];
                member.included = true;
                let object = member.object.clone();
                let origin = format!("{} ({})", member_path.display(), member_name);
                let index = loaded.len();
                define_object_symbols(&origin, index, &object, &mut defined)?;
                loaded.push(LoadedObject { origin, object });
                pulled = true;
                break;
            }
        }
        if !pulled {
            break;
        }
    }

    if let Some(entry) = &entry {
        if !defined.contains_key(entry) {
            return Err(format!("undefined entry symbol `{entry}`"));
        }
    }

    // Classify the remaining undefined symbols into DLL import groups: the
    // built-in kernel32 allowlist, explicitly declared `extern fn` symbols
    // bound to their declared DLL (or kernel32.dll when no library is named),
    // or hard errors.
    let mut dll_symbols: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut hard_missing: Vec<String> = Vec::new();
    let mut needed = collect_needed(entry.as_deref(), &loaded);
    if options.shared {
        needed.extend(requested_exports.iter().cloned());
    }
    for name in needed {
        if defined.contains_key(&name) {
            continue;
        }
        let bare = name.strip_prefix("__imp_").unwrap_or(&name);
        if let Some(import) = import_name_for(&name) {
            dll_symbols
                .entry(IMPORT_DLL.to_string())
                .or_default()
                .insert(import.to_string());
        } else if let Some(declared) = declared_windows_import_library(options, bare)? {
            let dll = declared.unwrap_or_else(|| IMPORT_DLL.to_string());
            dll_symbols.entry(dll).or_default().insert(bare.to_string());
        } else {
            hard_missing.push(name);
        }
    }
    if !hard_missing.is_empty() {
        return Err(format!("undefined symbol: {}", hard_missing.join(", ")));
    }
    let mut dll_entries: Vec<(String, Vec<String>)> = Vec::new();
    let mut imports: Vec<String> = Vec::new();
    let mut import_index: BTreeMap<String, usize> = BTreeMap::new();
    for (dll, symbols) in dll_symbols {
        let symbols: Vec<String> = symbols.into_iter().collect();
        for symbol in &symbols {
            if import_index.contains_key(symbol) {
                return Err(format!(
                    "symbol `{symbol}` is imported from multiple DLLs"
                ));
            }
            import_index.insert(symbol.clone(), imports.len());
            imports.push(symbol.clone());
        }
        dll_entries.push((dll, symbols));
    }

    // DLL export surface: globals defined by command-line input objects plus
    // explicitly requested archive symbols, name-sorted for determinism.
    let exports: Vec<String> = if options.shared {
        let mut names: BTreeSet<String> = defined
            .iter()
            .filter(|(_, location)| location.object < input_object_count)
            .map(|(name, _)| name.clone())
            .collect();
        for name in &requested_exports {
            if defined.contains_key(name) {
                names.insert(name.clone());
            }
        }
        let names: Vec<String> = names.into_iter().collect();
        if names.is_empty() {
            return Err(
                "DLL has no exported symbols (no global definitions in the input objects)"
                    .to_string(),
            );
        }
        names
    } else {
        Vec::new()
    };

    // Merge input sections. `.bss` keeps its virtual size but no raw bytes.
    let mut outputs = vec![
        OutSection::new(
            ".text",
            SCN_CNT_CODE | SCN_MEM_EXECUTE | SCN_MEM_READ | SCN_ALIGN_16,
        ),
        OutSection::new(
            ".rdata",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_ALIGN_8,
        ),
        OutSection::new(
            ".data",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_WRITE | SCN_ALIGN_8,
        ),
        OutSection::new(
            ".bss",
            SCN_CNT_UNINITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_WRITE | SCN_ALIGN_8,
        ),
        OutSection::new(
            ".pdata",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_ALIGN_4,
        ),
        OutSection::new(
            ".xdata",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_ALIGN_4,
        ),
        OutSection::new(
            ".idata",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_WRITE | SCN_ALIGN_4,
        ),
        OutSection::new(
            ".edata",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_ALIGN_4,
        ),
        OutSection::new(
            ".rsrc",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_ALIGN_4,
        ),
        OutSection::new(
            ".reloc",
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_DISCARDABLE | SCN_ALIGN_2,
        ),
    ];
    outputs[3].is_bss = true;

    // Debug sections (v0.5 M22T) are merged by name into dedicated discardable
    // output sections appended after the fixed layout. Names are sorted so the
    // output is deterministic regardless of input order.
    let mut debug_names: BTreeSet<String> = BTreeSet::new();
    for loaded_object in &loaded {
        for section in &loaded_object.object.sections {
            if section.kind == SectionKind::Debug {
                debug_names.insert(section.name.clone());
            }
        }
    }
    let mut debug_outputs: BTreeMap<String, usize> = BTreeMap::new();
    for name in debug_names {
        let index = outputs.len();
        outputs.push(OutSection::new(
            name.clone(),
            SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_DISCARDABLE,
        ));
        debug_outputs.insert(name, index);
    }

    let mut placements: Vec<Vec<Option<(usize, u64)>>> = Vec::with_capacity(loaded.len());
    for loaded_object in &loaded {
        let object = &loaded_object.object;
        let mut placement = vec![None; object.sections.len()];
        for section_index in 0..object.sections.len() {
            let section = &object.sections[section_index];
            let output_index = if section.kind == SectionKind::Debug {
                *debug_outputs.get(&section.name).expect("debug section output")
            } else if let Some(output_index) = output_index_for_kind(section.kind) {
                output_index
            } else {
                match section.kind {
                    SectionKind::NoteGnuStack => continue,
                    SectionKind::EhFrame => {
                        return Err(format!(
                            "section `{}` in {} is not supported in PE output (Windows uses .pdata/.xdata unwind data)",
                            section.name, loaded_object.origin
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "section `{}` in {} is not supported in PE output",
                            section.name, loaded_object.origin
                        ));
                    }
                }
            };
            let output = &mut outputs[output_index];
            let align = section.align.max(1);
            output.align = output.align.max(align);
            let offset = align_up(output.data.len() as u64, align);
            output.data.resize(offset as usize, 0);
            placement[section_index] = Some((output_index, offset));
            output.data.extend_from_slice(&section.data);
        }
        placements.push(placement);
    }

    // Reserve one 16-byte thunk per import in `.text` before layout.
    let mut thunk_offsets: Vec<u64> = Vec::with_capacity(imports.len());
    for _ in &imports {
        let offset = align_up(outputs[0].data.len() as u64, 16);
        outputs[0].data.resize(offset as usize + 16, 0x90);
        outputs[0].align = outputs[0].align.max(16);
        thunk_offsets.push(offset);
    }

    let idata_layout = if imports.is_empty() {
        None
    } else {
        let layout = IdataLayout::new(&dll_entries);
        outputs[6].data.resize(layout.size as usize, 0);
        outputs[6].align = outputs[6].align.max(4);
        Some(layout)
    };

    // Reserve `.edata` for the DLL export directory (M22K).
    let export_layout = if options.shared {
        let dll_name = dll_name_for(&options.output);
        let layout = ExportLayout::new(&exports, &dll_name);
        outputs[7].data.resize(layout.size as usize, 0);
        outputs[7].align = outputs[7].align.max(4);
        Some(layout)
    } else {
        None
    };

    // Absolute 32/64-bit sites require a `.reloc` section header even before
    // their final size is known; count them from the input relocations.
    let has_base_reloc = loaded
        .iter()
        .enumerate()
        .any(|(object_index, loaded_object)| {
            loaded_object
                .object
                .sections
                .iter()
                .enumerate()
                .any(|(section_index, section)| {
                    placements[object_index][section_index].is_some()
                        && section
                            .relocs
                            .iter()
                            .any(|reloc| matches!(reloc.kind, RelocKind::Abs64 | RelocKind::Abs32))
                })
        });

    // Lay out headers and sections. `.reloc` is handled last because its size
    // depends on the relocation sites collected during application.
    let section_count = outputs
        .iter()
        .enumerate()
        .filter(|(index, output)| !output.data.is_empty() || (*index == 9 && has_base_reloc))
        .count();
    if section_count == 0 {
        return Err("no sections to link".to_string());
    }
    let header_size = 64 + 4 + 20 + OPTIONAL_HEADER_SIZE + section_count * 40;
    let size_of_headers = align_up(header_size as u64, FILE_ALIGN);
    let mut rva_cursor = size_of_headers;
    let mut file_cursor = size_of_headers;
    for (index, output) in outputs.iter_mut().enumerate() {
        if index == 9 {
            continue;
        }
        if output.data.is_empty() {
            continue;
        }
        output.virtual_size = output.data.len() as u64;
        output.rva = align_up(rva_cursor, SECTION_ALIGN);
        output.raw_size = if output.is_bss {
            0
        } else {
            align_up(output.data.len() as u64, FILE_ALIGN)
        };
        output.raw_offset = if output.raw_size > 0 {
            align_up(file_cursor, FILE_ALIGN)
        } else {
            0
        };
        rva_cursor = output.rva + align_up(output.virtual_size, SECTION_ALIGN);
        if output.raw_size > 0 {
            file_cursor = output.raw_offset + output.raw_size;
        }
    }

    // Fill `.idata` now that its RVA is known.
    let mut idata_directory = (0u64, 0u64);
    let mut iat_directory = (0u64, 0u64);
    let mut iat_rva = 0u64;
    let mut iat_slot_offsets: Vec<u64> = Vec::new();
    if let Some(layout) = &idata_layout {
        let idata = &mut outputs[6];
        let base_rva = idata.rva;
        let iat_base_rva = base_rva + layout.iat_offset;
        iat_rva = iat_base_rva;
        iat_slot_offsets = layout.iat_slot_offsets.clone();

        let data = &mut idata.data;
        for (dll_index, dll) in layout.dlls.iter().enumerate() {
            let descriptor = 20 * dll_index;
            put_u32(data, descriptor, (base_rva + dll.ilt_offset) as u32)?;
            put_u32(data, descriptor + 4, 0)?; // TimeDateStamp
            put_u32(data, descriptor + 8, 0)?; // ForwarderChain
            put_u32(data, descriptor + 12, (base_rva + dll.name_offset) as u32)?;
            put_u32(data, descriptor + 16, (base_rva + dll.iat_offset) as u32)?;

            for (index, hint_offset) in dll.hint_offsets.iter().enumerate() {
                let entry = (base_rva + hint_offset) as u64;
                put_u64(data, dll.ilt_offset as usize + 8 * index, entry)?;
                put_u64(data, dll.iat_offset as usize + 8 * index, entry)?;
            }
            put_u64(data, dll.ilt_offset as usize + 8 * dll.symbols.len(), 0)?;
            put_u64(data, dll.iat_offset as usize + 8 * dll.symbols.len(), 0)?;

            for (index, name) in dll.symbols.iter().enumerate() {
                let at = dll.hint_offsets[index] as usize;
                put_u16(data, at, 0)?; // hint
                let start = at + 2;
                let end = start + name.len();
                if end >= data.len() {
                    return Err("internal: import hint/name table overflow".to_string());
                }
                data[start..end].copy_from_slice(name.as_bytes());
                data[end] = 0;
            }
            let dll_at = dll.name_offset as usize;
            let dll_end = dll_at + dll.name.len();
            if dll_end >= data.len() {
                return Err("internal: import DLL name overflow".to_string());
            }
            data[dll_at..dll_end].copy_from_slice(dll.name.as_bytes());
            data[dll_end] = 0;
        }
        // The final descriptor is the all-zero terminator (already zeroed).

        idata_directory = (base_rva, 20 * (layout.dlls.len() as u64 + 1));
        iat_directory = (iat_base_rva, layout.iat_size);
    }

    // Fill `.edata` now that its RVA is known (M22K). Export ordinals are
    // 1-based and follow the name-sorted EAT order.
    let mut export_directory = (0u64, 0u64);
    if let Some(layout) = &export_layout {
        let function_rvas: Vec<u32> = exports
            .iter()
            .map(|name| {
                let location = defined
                    .get(name)
                    .ok_or_else(|| format!("internal: exported symbol `{name}` is undefined"))?;
                let (output_index, offset) = placements[location.object][location.section]
                    .ok_or_else(|| {
                        format!("internal: exported symbol `{name}` has no placement")
                    })?;
                let rva = outputs[output_index].rva + offset + location.value;
                u32::try_from(rva)
                    .map_err(|_| format!("export `{name}` exceeds the 32-bit RVA space"))
            })
            .collect::<Result<_, String>>()?;
        let dll_name = dll_name_for(&options.output);
        let edata = &mut outputs[7];
        let base_rva = edata.rva;
        let data = &mut edata.data;
        put_u32(data, 0, 0)?; // Characteristics
        put_u32(data, 4, 0)?; // TimeDateStamp
        put_u16(data, 8, 0)?; // MajorVersion
        put_u16(data, 10, 0)?; // MinorVersion
        put_u32(data, 12, (base_rva + layout.dll_name_offset) as u32)?; // Name
        put_u32(data, 16, 1)?; // Base (ordinals start at 1)
        put_u32(data, 20, exports.len() as u32)?; // NumberOfFunctions
        put_u32(data, 24, exports.len() as u32)?; // NumberOfNames
        put_u32(data, 28, (base_rva + layout.eat_offset) as u32)?;
        put_u32(data, 32, (base_rva + layout.names_offset) as u32)?;
        put_u32(data, 36, (base_rva + layout.ordinals_offset) as u32)?;

        for (index, rva) in function_rvas.iter().enumerate() {
            put_u32(data, layout.eat_offset as usize + 4 * index, *rva)?;
            put_u32(
                data,
                layout.names_offset as usize + 4 * index,
                (base_rva + layout.name_offsets[index]) as u32,
            )?;
            put_u16(
                data,
                layout.ordinals_offset as usize + 2 * index,
                index as u16,
            )?;
        }
        for (index, name) in exports.iter().enumerate() {
            let at = layout.name_offsets[index] as usize;
            let end = at + name.len();
            if end >= data.len() {
                return Err("internal: export name table overflow".to_string());
            }
            data[at..end].copy_from_slice(name.as_bytes());
            data[end] = 0;
        }
        let dll_at = layout.dll_name_offset as usize;
        let dll_end = dll_at + dll_name.len();
        if dll_end >= data.len() {
            return Err("internal: export DLL name overflow".to_string());
        }
        data[dll_at..dll_end].copy_from_slice(dll_name.as_bytes());
        data[dll_end] = 0;

        export_directory = (base_rva, layout.size);
    }

    // Fill import thunks (`jmp qword ptr [rip+disp32]`) against the IAT slots.
    let text_rva = outputs[0].rva;
    for (index, _name) in imports.iter().enumerate() {
        let iat_slot = IMAGE_BASE + iat_rva + iat_slot_offsets[index];
        let thunk_va = IMAGE_BASE + text_rva + thunk_offsets[index];
        let displacement = iat_slot as i64 - (thunk_va + 6) as i64;
        let narrow = i32::try_from(displacement).map_err(|_| {
            format!(
                "import thunk displacement for `{}` does not fit in 32 bits",
                imports[index]
            )
        })?;
        let at = thunk_offsets[index] as usize;
        outputs[0].data[at] = 0xff;
        outputs[0].data[at + 1] = 0x25;
        outputs[0].data[at + 2..at + 6].copy_from_slice(&narrow.to_le_bytes());
    }

    // Apply relocations and collect base-relocation sites.
    let mut reloc_sites: Vec<(u32, u16)> = Vec::new();
    let context = ResolveCtx {
        loaded: &loaded,
        placements: &placements,
        outputs: &outputs,
        defined: &defined,
        import_index: &import_index,
        iat_rva,
        iat_slot_offsets: &iat_slot_offsets,
        text_rva,
        thunk_offsets: &thunk_offsets,
    };
    let mut pending: Vec<(usize, usize, RelocKind, u64, String)> = Vec::new();
    for (object_index, loaded_object) in loaded.iter().enumerate() {
        for section_index in 0..loaded_object.object.sections.len() {
            let Some(&Some((output_index, base_offset))) =
                placements[object_index].get(section_index)
            else {
                continue;
            };
            let section = &loaded_object.object.sections[section_index];
            for reloc in &section.relocs {
                let resolved = context
                    .resolve(&reloc.symbol, object_index)
                    .ok_or_else(|| {
                        format!(
                            "internal: unresolved symbol `{}` referenced by {}",
                            reloc.symbol, loaded_object.origin
                        )
                    })?;
                let patch_offset = base_offset
                    .checked_add(reloc.offset)
                    .ok_or_else(|| "relocation offset overflow".to_string())?;
                let width = if reloc.kind == RelocKind::Abs64 { 8 } else { 4 };
                let addend =
                    read_addend(&outputs[output_index].data, patch_offset as usize, width)?;
                let site_rva = outputs[output_index]
                    .rva
                    .checked_add(patch_offset)
                    .ok_or_else(|| "relocation site overflow".to_string())?;
                let site_rva_u32 = u32::try_from(site_rva)
                    .map_err(|_| "image address space exceeds 32-bit RVAs".to_string())?;

                let value: u64 = match reloc.kind {
                    RelocKind::Pc32 | RelocKind::Plt32 => {
                        let target = match resolved {
                            Resolved::Defined { va, .. } => va,
                            Resolved::Import { va, direct } => {
                                if !direct {
                                    return Err(format!(
                                        "import `{}` is referenced by a non-call relocation in {} (only call-site thunks are supported)",
                                        reloc.symbol, loaded_object.origin
                                    ));
                                }
                                va
                            }
                        };
                        let p = IMAGE_BASE + site_rva;
                        let displacement = target as i64 + addend - p as i64;
                        i32::try_from(displacement).map_err(|_| {
                            format!(
                                "relocation overflow for `{}` in {}: {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin, displacement
                            )
                        })? as i64 as u64
                    }
                    RelocKind::Abs64 => {
                        let target = match resolved {
                            Resolved::Defined { va, .. } => va,
                            Resolved::Import { va, .. } => va,
                        };
                        reloc_sites.push((site_rva_u32, IMAGE_REL_BASED_DIR64));
                        target.wrapping_add(addend as u64)
                    }
                    RelocKind::Abs32 => {
                        let target = match resolved {
                            Resolved::Defined { va, .. } => va,
                            Resolved::Import { va, .. } => va,
                        };
                        let absolute = target as i64 + addend;
                        let narrow = u32::try_from(absolute).map_err(|_| {
                            format!(
                                "absolute 32-bit relocation for `{}` in {} cannot represent 0x{:x} with image base 0x{:x}",
                                reloc.symbol, loaded_object.origin, absolute, IMAGE_BASE
                            )
                        })?;
                        reloc_sites.push((site_rva_u32, IMAGE_REL_BASED_HIGHLOW));
                        narrow as u64
                    }
                    RelocKind::Abs32Nb => {
                        let target = match resolved {
                            Resolved::Defined { va, .. } => va,
                            Resolved::Import { va, .. } => va,
                        };
                        let rva = target as i64 + addend - IMAGE_BASE as i64;
                        u32::try_from(rva).map_err(|_| {
                            format!(
                                "RVA relocation for `{}` in {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin
                            )
                        })? as u64
                    }
                    RelocKind::SecRel => {
                        let section_offset = match resolved {
                            Resolved::Defined { section_offset, .. } => section_offset,
                            Resolved::Import { .. } => {
                                return Err(format!(
                                    "section-relative relocation for import `{}` in {} is not supported",
                                    reloc.symbol, loaded_object.origin
                                ));
                            }
                        };
                        let value = section_offset as i64 + addend;
                        u32::try_from(value).map_err(|_| {
                            format!(
                                "section-relative relocation for `{}` in {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin
                            )
                        })? as u64
                    }
                };
                pending.push((
                    output_index,
                    patch_offset as usize,
                    reloc.kind,
                    value,
                    reloc.symbol.clone(),
                ));
            }
        }
    }
    for (output_index, patch_offset, kind, value, symbol) in pending {
        write_patched(
            &mut outputs[output_index].data,
            patch_offset,
            kind,
            value,
            &symbol,
        )?;
    }

    // Build `.reloc` and lay it out after the other sections.
    let reloc_directory;
    if has_base_reloc {
        let data = build_relocations(&mut reloc_sites);
        if data.is_empty() {
            return Err(
                "internal: base relocations were expected but none were produced".to_string(),
            );
        }
        let output = &mut outputs[9];
        output.virtual_size = data.len() as u64;
        output.rva = align_up(rva_cursor, SECTION_ALIGN);
        output.raw_size = align_up(output.virtual_size, FILE_ALIGN);
        output.raw_offset = align_up(file_cursor, FILE_ALIGN);
        output.data = data;
        rva_cursor = output.rva + align_up(output.virtual_size, SECTION_ALIGN);
        let _ = file_cursor;
        reloc_directory = (output.rva, output.virtual_size);
    } else {
        reloc_directory = (0, 0);
    }
    let size_of_image = align_up(rva_cursor, SECTION_ALIGN);

    // Entry point. DLLs have no default entry; an explicit `--entry` symbol is
    // still resolved and published.
    let entry_rva = if let Some(entry) = &entry {
        let location = defined
            .get(entry)
            .ok_or_else(|| format!("undefined entry symbol `{entry}`"))?;
        let (entry_output, entry_offset) = placements[location.object][location.section]
            .ok_or_else(|| "internal: entry symbol has no placement".to_string())?;
        outputs[entry_output].rva + entry_offset + location.value
    } else {
        0
    };
    let entry_rva_u32 =
        u32::try_from(entry_rva).map_err(|_| "entry point exceeds 32-bit RVAs".to_string())?;

    let exception_directory = if outputs[4].data.is_empty() {
        (0, 0)
    } else {
        (outputs[4].rva, outputs[4].virtual_size)
    };

    let resource_directory = if outputs[8].data.is_empty() {
        (0, 0)
    } else {
        (outputs[8].rva, outputs[8].virtual_size)
    };

    let mut sections: Vec<&OutSection> = outputs
        .iter()
        .enumerate()
        .filter(|(index, output)| !output.data.is_empty() || (*index == 9 && has_base_reloc))
        .map(|(_, output)| output)
        .collect();
    // Ascending RVA order: debug sections are appended after `.reloc` in the
    // output vector but laid out before it in address space.
    sections.sort_by_key(|section| section.rva);

    let text_raw = outputs[0].raw_size;
    let initialized_data = sections
        .iter()
        .filter(|section| section.name != ".text" && !section.is_bss)
        .map(|section| section.raw_size)
        .sum::<u64>();
    let uninitialized_data = if outputs[3].data.is_empty() {
        0
    } else {
        outputs[3].virtual_size
    };
    let dll_characteristics = IMAGE_DLLCHARACTERISTICS_NX_COMPAT
        | IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA
        | IMAGE_DLLCHARACTERISTICS_TERMINAL_SERVER_AWARE
        | if has_base_reloc {
            IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE
        } else {
            0
        };
    let characteristics = IMAGE_FILE_EXECUTABLE_IMAGE
        | IMAGE_FILE_LARGE_ADDRESS_AWARE
        | if options.shared { IMAGE_FILE_DLL } else { 0 }
        | if has_base_reloc {
            0
        } else {
            IMAGE_FILE_RELOCS_STRIPPED
        };

    let image = write_image(
        &sections,
        size_of_headers,
        size_of_image,
        entry_rva_u32,
        text_raw,
        initialized_data,
        uninitialized_data,
        dll_characteristics,
        characteristics,
        idata_directory,
        exception_directory,
        reloc_directory,
        iat_directory,
        export_directory,
        resource_directory,
    )?;

    if let Some(parent) = options.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }
    fs::write(&options.output, image)
        .map_err(|error| format!("cannot write {}: {error}", options.output.display()))?;

    let mut symbols: Vec<(String, u64)> = defined
        .iter()
        .filter_map(|(name, location)| {
            let (output_index, offset) = placements[location.object][location.section]?;
            Some((
                name.clone(),
                IMAGE_BASE + outputs[output_index].rva + offset + location.value,
            ))
        })
        .collect();
    symbols.sort_by(|left, right| left.0.cmp(&right.0));

    Ok(LinkSummary {
        entry: entry.unwrap_or_default(),
        entry_address: IMAGE_BASE + entry_rva,
        text_size: outputs[0].virtual_size,
        rodata_size: outputs[1].virtual_size,
        data_size: outputs[2].virtual_size,
        symbols,
        dynamic_imports: imports,
        shared: options.shared,
        exports,
    })
}

/// The export directory names the DLL after the output file (base name only,
/// no directories), keeping the image independent of the build location.
fn dll_name_for(output: &Path) -> String {
    output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "tess.dll".to_string())
}

fn validate_target(target: &str) -> Result<(), String> {
    if !cfg!(target_arch = "x86_64") {
        return Err("E4020: PE output requires an x86-64 host".to_string());
    }
    if target.is_empty() || target == HOST_TARGET {
        return Ok(());
    }
    Err(format!(
        "E4020: `tess-link` PE output supports `{HOST_TARGET}` only (requested `{target}`)"
    ))
}

/// Look up an explicitly declared Windows import binding (`extern fn`,
/// v0.6.1/v0.6.2). `Ok(None)` means the symbol was not declared;
/// `Ok(Some(None))` binds it to `kernel32.dll`; `Ok(Some(Some(dll)))` binds it
/// to a named third-party DLL.
fn declared_windows_import_library(
    options: &LinkOptions,
    symbol: &str,
) -> Result<Option<Option<String>>, String> {
    let mut found: Option<&ImportAllow> = None;
    for binding in &options.allow_imports {
        if binding.symbol != symbol {
            continue;
        }
        if let Some(previous) = found {
            if previous.library != binding.library {
                let left = previous.library.as_deref().unwrap_or(IMPORT_DLL);
                let right = binding.library.as_deref().unwrap_or(IMPORT_DLL);
                return Err(format!(
                    "symbol `{symbol}` is declared against multiple libraries (`{left}` and `{right}`)"
                ));
            }
        } else {
            found = Some(binding);
        }
    }
    Ok(found.map(|binding| binding.library.clone()))
}

fn import_name_for(name: &str) -> Option<&'static str> {
    let bare = name.strip_prefix("__imp_").unwrap_or(name);
    KERNEL32_IMPORTS
        .iter()
        .find(|candidate| **candidate == bare)
        .copied()
}

fn parse_archive_member(path: &Path, member: ArchiveMember) -> Result<ArchiveMemberObject, String> {
    let object = ObjectFile::parse(&member.data)
        .map_err(|error| format!("{} ({}): {error}", path.display(), member.name))?;
    require_coff(&object, path)?;
    Ok(ArchiveMemberObject {
        name: member.name,
        object,
        included: false,
    })
}

fn require_coff(object: &ObjectFile, path: &Path) -> Result<(), String> {
    if object.format != ObjectFormat::CoffX64 {
        return Err(format!(
            "{}: `tess-link` PE output accepts COFF x64 objects only; ELF inputs are rejected",
            path.display()
        ));
    }
    Ok(())
}

fn define_object_symbols(
    origin: &str,
    object_index: usize,
    object: &ObjectFile,
    defined: &mut BTreeMap<String, SymbolLocation>,
) -> Result<(), String> {
    for symbol in &object.symbols {
        if !symbol.global || symbol.name.is_empty() {
            continue;
        }
        let Some(section) = symbol.section else {
            continue;
        };
        let location = SymbolLocation {
            object: object_index,
            section,
            value: symbol.value,
        };
        if let Some(previous) = defined.insert(symbol.name.clone(), location) {
            return Err(format!(
                "duplicate symbol `{}` (defined in object {} and {})",
                symbol.name, previous.object, origin
            ));
        }
    }
    Ok(())
}

fn collect_needed(entry: Option<&str>, loaded: &[LoadedObject]) -> BTreeSet<String> {
    let mut needed = BTreeSet::new();
    if let Some(entry) = entry {
        needed.insert(entry.to_string());
    }
    for loaded_object in loaded {
        for symbol in &loaded_object.object.symbols {
            if symbol.section.is_none() && !symbol.name.is_empty() {
                needed.insert(symbol.name.clone());
            }
        }
    }
    needed
}

fn find_archive_definition(archives: &[ArchiveGroup], name: &str) -> Option<(usize, usize)> {
    for (group_index, group) in archives.iter().enumerate() {
        for (member_index, member) in group.members.iter().enumerate() {
            if member.included {
                continue;
            }
            if member
                .object
                .symbols
                .iter()
                .any(|symbol| symbol.global && symbol.section.is_some() && symbol.name == name)
            {
                return Some((group_index, member_index));
            }
        }
    }
    None
}

fn output_index_for_kind(kind: SectionKind) -> Option<usize> {
    match kind {
        SectionKind::Text => Some(0),
        SectionKind::Rodata => Some(1),
        SectionKind::Data => Some(2),
        SectionKind::Bss => Some(3),
        SectionKind::Pdata => Some(4),
        SectionKind::Xdata => Some(5),
        SectionKind::Resource => Some(8),
        SectionKind::Debug | SectionKind::EhFrame | SectionKind::NoteGnuStack => None,
    }
}

fn read_addend(data: &[u8], offset: usize, width: usize) -> Result<i64, String> {
    if width == 8 {
        let bytes = data
            .get(offset..offset + 8)
            .ok_or_else(|| "relocation offset outside section".to_string())?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(bytes);
        Ok(i64::from_le_bytes(raw))
    } else {
        let bytes = data
            .get(offset..offset + 4)
            .ok_or_else(|| "relocation offset outside section".to_string())?;
        let mut raw = [0u8; 4];
        raw.copy_from_slice(bytes);
        Ok(i32::from_le_bytes(raw) as i64)
    }
}

fn write_patched(
    data: &mut [u8],
    offset: usize,
    kind: RelocKind,
    value: u64,
    symbol: &str,
) -> Result<(), String> {
    let width = if kind == RelocKind::Abs64 { 8 } else { 4 };
    let end = offset
        .checked_add(width)
        .ok_or_else(|| format!("relocation for `{symbol}` out of bounds"))?;
    if end > data.len() {
        return Err(format!(
            "relocation for `{symbol}` out of bounds at {offset}"
        ));
    }
    if width == 8 {
        data[offset..end].copy_from_slice(&value.to_le_bytes());
    } else {
        data[offset..end].copy_from_slice(&(value as u32).to_le_bytes());
    }
    Ok(())
}

fn build_relocations(sites: &mut Vec<(u32, u16)>) -> Vec<u8> {
    if sites.is_empty() {
        return Vec::new();
    }
    sites.sort();
    sites.dedup();
    let mut out = Vec::new();
    let mut index = 0;
    while index < sites.len() {
        let page = sites[index].0 & !0xfff;
        let mut end = index;
        while end < sites.len() && (sites[end].0 & !0xfff) == page {
            end += 1;
        }
        let mut entries: Vec<u16> = sites[index..end]
            .iter()
            .map(|(rva, kind)| ((*kind as u16) << 12) | ((*rva & 0xfff) as u16))
            .collect();
        entries.sort();
        let mut block_size = 8 + entries.len() * 2;
        let pad = (4 - block_size % 4) % 4;
        block_size += pad;
        out.extend_from_slice(&page.to_le_bytes());
        out.extend_from_slice(&(block_size as u32).to_le_bytes());
        for entry in entries {
            out.extend_from_slice(&entry.to_le_bytes());
        }
        out.resize(out.len() + pad, 0);
        index = end;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn write_image(
    sections: &[&OutSection],
    size_of_headers: u64,
    size_of_image: u64,
    entry_rva: u32,
    size_of_code: u64,
    size_of_initialized_data: u64,
    size_of_uninitialized_data: u64,
    dll_characteristics: u16,
    characteristics: u16,
    idata_directory: (u64, u64),
    exception_directory: (u64, u64),
    reloc_directory: (u64, u64),
    iat_directory: (u64, u64),
    export_directory: (u64, u64),
    resource_directory: (u64, u64),
) -> Result<Vec<u8>, String> {
    let mut file = vec![0u8; size_of_headers as usize];

    // DOS header: `MZ`, with `e_lfanew` pointing at the PE signature.
    file[0] = b'M';
    file[1] = b'Z';
    put_u32(&mut file, 0x3c, 0x40)?;

    // PE signature and COFF file header.
    file[0x40..0x44].copy_from_slice(b"PE\0\0");
    put_u16(&mut file, 0x44, 0x8664)?; // Machine
    put_u16(&mut file, 0x46, sections.len() as u16)?;
    put_u32(&mut file, 0x48, 0)?; // TimeDateStamp
    put_u32(&mut file, 0x4c, 0)?; // PointerToSymbolTable
    put_u32(&mut file, 0x50, 0)?; // NumberOfSymbols
    put_u16(&mut file, 0x54, OPTIONAL_HEADER_SIZE as u16)?;
    put_u16(&mut file, 0x56, characteristics)?;

    // PE32+ optional header.
    let opt = 0x58usize;
    put_u16(&mut file, opt, 0x20b)?;
    file[opt + 2] = 1; // MajorLinkerVersion
    file[opt + 3] = 0; // MinorLinkerVersion
    put_u32(&mut file, opt + 4, size_of_code as u32)?;
    put_u32(&mut file, opt + 8, size_of_initialized_data as u32)?;
    put_u32(&mut file, opt + 12, size_of_uninitialized_data as u32)?;
    put_u32(&mut file, opt + 16, entry_rva)?;
    let base_of_code = sections
        .iter()
        .find(|section| section.name == ".text")
        .map(|section| section.rva)
        .unwrap_or(0);
    put_u32(&mut file, opt + 20, base_of_code as u32)?;
    put_u64(&mut file, opt + 24, IMAGE_BASE)?;
    put_u32(&mut file, opt + 32, SECTION_ALIGN as u32)?;
    put_u32(&mut file, opt + 36, FILE_ALIGN as u32)?;
    put_u16(&mut file, opt + 40, 6)?; // MajorOperatingSystemVersion
    put_u16(&mut file, opt + 42, 0)?;
    put_u16(&mut file, opt + 44, 0)?; // MajorImageVersion
    put_u16(&mut file, opt + 46, 0)?;
    put_u16(&mut file, opt + 48, 6)?; // MajorSubsystemVersion
    put_u16(&mut file, opt + 50, 0)?;
    put_u32(&mut file, opt + 52, 0)?; // Win32VersionValue
    put_u32(&mut file, opt + 56, size_of_image as u32)?;
    put_u32(&mut file, opt + 60, size_of_headers as u32)?;
    put_u32(&mut file, opt + 64, 0)?; // CheckSum
    put_u16(&mut file, opt + 68, 3)?; // Subsystem: console
    put_u16(&mut file, opt + 70, dll_characteristics)?;
    put_u64(&mut file, opt + 72, STACK_RESERVE)?; // SizeOfStackReserve
    put_u64(&mut file, opt + 80, STACK_COMMIT)?; // SizeOfStackCommit
    put_u64(&mut file, opt + 88, 0x10_0000)?; // SizeOfHeapReserve
    put_u64(&mut file, opt + 96, 0x1000)?; // SizeOfHeapCommit
    put_u32(&mut file, opt + 104, 0)?; // LoaderFlags
    put_u32(&mut file, opt + 108, NUMBER_OF_DIRECTORIES as u32)?;

    let directories = [
        export_directory,    // export
        idata_directory,     // import
        resource_directory,  // resource
        exception_directory, // exception
        (0, 0),              // certificate
        reloc_directory,     // base relocation
        (0, 0),              // debug
        (0, 0),              // architecture
        (0, 0),              // global pointer
        (0, 0),              // TLS
        (0, 0),              // load config
        (0, 0),              // bound import
        iat_directory,       // IAT
        (0, 0),              // delay import
        (0, 0),              // COM descriptor
        (0, 0),              // reserved
    ];
    for (index, (rva, size)) in directories.iter().enumerate() {
        let at = opt + 112 + index * 8;
        put_u32(&mut file, at, *rva as u32)?;
        put_u32(&mut file, at + 4, *size as u32)?;
    }

    // Long section names (v0.5 M22T). PE section headers only hold eight
    // bytes; longer names use `/offset` and a non-standard COFF string table
    // appended after the raw sections (the lld-link convention that lets
    // debuggers find `.debug_info` and friends). Offsets include the 4-byte
    // string-table size header.
    let mut strings: Vec<u8> = Vec::new();
    let mut long_offsets: Vec<Option<u32>> = Vec::with_capacity(sections.len());
    for section in sections {
        if section.name.len() > 8 {
            let offset = 4 + strings.len();
            strings.extend_from_slice(section.name.as_bytes());
            strings.push(0);
            long_offsets.push(Some(offset as u32));
        } else {
            long_offsets.push(None);
        }
    }

    // Section table.
    let table = opt + OPTIONAL_HEADER_SIZE;
    for (index, section) in sections.iter().enumerate() {
        let at = table + index * 40;
        if let Some(offset) = long_offsets[index] {
            let name = format!("/{offset}");
            if name.len() > 8 {
                return Err(format!(
                    "section name offset for `{}` does not fit in the PE section header",
                    section.name
                ));
            }
            file[at..at + name.len()].copy_from_slice(name.as_bytes());
        } else {
            let name = section.name.as_bytes();
            file[at..at + name.len()].copy_from_slice(name);
        }
        put_u32(&mut file, at + 8, section.virtual_size as u32)?;
        put_u32(&mut file, at + 12, section.rva as u32)?;
        put_u32(&mut file, at + 16, section.raw_size as u32)?;
        put_u32(&mut file, at + 20, section.raw_offset as u32)?;
        put_u32(&mut file, at + 24, 0)?;
        put_u32(&mut file, at + 28, 0)?;
        put_u16(&mut file, at + 32, 0)?;
        put_u16(&mut file, at + 34, 0)?;
        put_u32(&mut file, at + 36, section.characteristics)?;
    }

    // Section contents, padded to `SizeOfRawData`.
    for section in sections {
        if section.raw_size == 0 {
            continue;
        }
        let start = section.raw_offset as usize;
        let end = start + section.raw_size as usize;
        if file.len() < end {
            file.resize(end, 0);
        }
        file[start..start + section.data.len()].copy_from_slice(&section.data);
    }

    // Append the COFF string table used by `/offset` section names. With
    // `NumberOfSymbols = 0`, readers locate it at `PointerToSymbolTable + 0`.
    if !strings.is_empty() {
        let table_offset = file.len();
        put_u32(&mut file, 0x4c, table_offset as u32)?; // PointerToSymbolTable
        let total = 4 + strings.len();
        file.extend_from_slice(&(total as u32).to_le_bytes());
        file.extend_from_slice(&strings);
    }
    Ok(file)
}

fn put_u16(data: &mut [u8], at: usize, value: u16) -> Result<(), String> {
    let slice = data
        .get_mut(at..at + 2)
        .ok_or_else(|| "internal: PE write out of bounds".to_string())?;
    slice.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u32(data: &mut [u8], at: usize, value: u32) -> Result<(), String> {
    let slice = data
        .get_mut(at..at + 4)
        .ok_or_else(|| "internal: PE write out of bounds".to_string())?;
    slice.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u64(data: &mut [u8], at: usize, value: u64) -> Result<(), String> {
    let slice = data
        .get_mut(at..at + 8)
        .ok_or_else(|| "internal: PE write out of bounds".to_string())?;
    slice.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn align_up(value: u64, align: u64) -> u64 {
    if align <= 1 {
        value
    } else {
        (value + align - 1) & !(align - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_file_matches_embedded_table() {
        let file = include_str!("../../../runtime/platform/windows/kernel32.imports");
        let listed: Vec<&str> = file
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        assert_eq!(listed, KERNEL32_IMPORTS);
    }
}
