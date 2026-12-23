//! Self-hosted ELF64 linker (v0.5 M22A/M22B).
//!
//! `tess-link` consumes ELF64 `ET_REL` objects and GNU `ar` archives, resolves
//! global symbols (pulling archive members on demand), applies the relocation
//! kinds emitted by the M20 assembler and writes an `ET_EXEC` image. No system
//! linker, `cc` or `ld` is invoked.
//!
//! Programs that reference the runtime's libc dependencies (`dlopen`, `dlsym`,
//! `dlerror`, `dlclose`, `longjmp`) are linked dynamically against
//! `libc.so.6`: a `PT_INTERP`, a `PT_DYNAMIC`, SysV `.hash`, `.dynsym`/`.dynstr`,
//! `.rela.plt` and PLT/GOT are emitted. All other undefined symbols fail the
//! link. Pure programs keep the static M22A image with no interpreter and no
//! `DT_NEEDED`.
//!
//! M22J adds a Windows x64 PE32+ path (`link::pe`): COFF objects and archives
//! are linked into a console executable with `kernel32.dll` imports, `.pdata`
//! exception data and `.reloc` base relocations; M22K adds `--shared` DLL
//! output with an `.edata` export directory, and M22L merges `.rsrc` sections
//! and publishes the PE resource directory. The public [`link`] entry
//! dispatches on the target triple; the Linux ELF logic below is unchanged.
//!
//! Since M22S Linux dynamic imports use lazy PLT binding: a `PLT0` resolver
//! stub plus one `jmp GOT` / `push index` / `jmp PLT0` stub per import, with
//! `R_X86_64_JUMP_SLOT` relocations applied on first call instead of
//! `DF_BIND_NOW`. Unsupported Windows features (debug/unwind input sections)
//! fail closed with `E4020` or a stable `tess-link: error:` message instead of
//! falling back to a system tool.

pub mod elf;
pub mod pe;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::obj::archive::{read_archive, ArchiveMember};
use crate::obj::{ObjectFile, ObjectFormat, RelocKind, SectionKind};

/// One explicitly allowed undefined symbol import (v0.6.1/v0.6.2).
///
/// `library: None` keeps the platform system library (`libc.so.6` on Linux,
/// `kernel32.dll` on Windows); `Some(name)` binds the symbol to a third-party
/// `.so` / `.dll` selected with `extern "lib" fn ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportAllow {
    pub symbol: String,
    pub library: Option<String>,
}

impl ImportAllow {
    pub fn system(symbol: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
            library: None,
        }
    }

    pub fn from_library(symbol: impl Into<String>, library: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
            library: Some(library.into()),
        }
    }
}

/// Linker invocation options.
#[derive(Debug, Clone, Default)]
pub struct LinkOptions {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    pub target: String,
    pub entry: Option<String>,
    pub print_map: bool,
    /// Write an `ET_DYN` shared object instead of an executable (M22F).
    pub shared: bool,
    /// Extra symbols to pull from archives and export from a shared object
    /// (M22G cdylib ABI helpers). Ignored for executable links.
    pub exports: Vec<String>,
    /// User-declared external symbols (`extern fn`, v0.6.1/v0.6.2). Undefined
    /// references to these names are allowed through the declared library (or
    /// the platform system library when no library is named: `libc.so.6` on
    /// Linux, `kernel32.dll` on Windows) in addition to the built-in runtime
    /// allowlist.
    pub allow_imports: Vec<ImportAllow>,
}

/// Result of a successful link.
#[derive(Debug, Clone)]
pub struct LinkSummary {
    pub entry: String,
    pub entry_address: u64,
    pub text_size: u64,
    pub rodata_size: u64,
    pub data_size: u64,
    /// Defined global symbols with their final virtual addresses, name-sorted.
    pub symbols: Vec<(String, u64)>,
    /// libc imports resolved through the PLT, name-sorted (empty for static).
    pub dynamic_imports: Vec<String>,
    /// Whether the output is an `ET_DYN` shared object (M22F).
    pub shared: bool,
    /// Exported symbols written to `.dynsym` for shared objects, name-sorted.
    pub exports: Vec<String>,
}

impl LinkSummary {
    /// Stable `--print-map` text.
    pub fn map_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "entry {} 0x{:x}\n",
            self.entry, self.entry_address
        ));
        out.push_str(&format!(
            "segments text={} rodata={} data={}\n",
            self.text_size, self.rodata_size, self.data_size
        ));
        if !self.dynamic_imports.is_empty() {
            out.push_str(&format!("imports {}\n", self.dynamic_imports.join(",")));
        }
        for (name, address) in &self.symbols {
            out.push_str(&format!("  0x{address:016x} {name}\n"));
        }
        out
    }
}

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

#[derive(Debug)]
struct OutputSection {
    data: Vec<u8>,
    align: u64,
    vaddr: u64,
    offset: u64,
}

/// File-only sections (`.debug_*`, `.eh_frame`) carried into the executable.
#[derive(Debug)]
struct ExtraSection {
    name: String,
    align: u64,
    data: Vec<u8>,
}

/// Reserved regions for the M22B dynamic tables inside the output sections.
#[derive(Debug)]
struct DynamicTables {
    imports: Vec<String>,
    plt_offset: u64,
    interp_offset: u64,
    dynstr_offset: u64,
    dynstr_len: u64,
    dynsym_offset: u64,
    rela_offset: u64,
    hash_offset: u64,
    dynamic_offset: u64,
    got_offset: u64,
    name_offsets: Vec<u32>,
    library_name_offsets: Vec<u32>,
    dynamic_count: u64,
}

/// Reserved regions for the M22F shared-object dynamic tables.
#[derive(Debug)]
struct SharedTables {
    imports: Vec<String>,
    exports: Vec<String>,
    plt_offset: u64,
    dynstr_offset: u64,
    dynstr_len: u64,
    dynsym_offset: u64,
    dynsym_count: u64,
    rela_plt_offset: u64,
    rela_dyn_offset: u64,
    rela_dyn_count: u64,
    hash_offset: u64,
    dynamic_offset: u64,
    dynamic_count: u64,
    got_offset: u64,
    export_name_offsets: Vec<u32>,
    import_name_offsets: Vec<u32>,
    library_name_offsets: Vec<u32>,
}

const PAGE: u64 = 0x1000;
const BASE_ADDRESS: u64 = 0x400000;

/// Linux interpreter used by dynamically linked executables.
const INTERP_PATH: &[u8] = b"/lib64/ld-linux-x86-64.so.2\0";
/// Dynamic library the runtime imports from.
const LIBC_SONAME: &str = "libc.so.6";
/// `R_X86_64_JUMP_SLOT` (`.rela.plt`).
const R_X86_64_JUMP_SLOT: u64 = 7;
/// `R_X86_64_RELATIVE` (`.rela.dyn`, shared objects only).
const R_X86_64_RELATIVE: u64 = 8;
/// Number of reserved GOT entries before the per-import slots.
const GOT_RESERVED: u64 = 3;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_PLTGOT: u64 = 3;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_STRSZ: u64 = 10;
const DT_SYMENT: u64 = 11;
const DT_PLTREL: u64 = 20;
const DT_JMPREL: u64 = 23;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
/// SysV hash bucket count (a conventional prime keeps lookups short).
const HASH_BUCKETS: u64 = 101;

/// libc symbols the Tess runtime may import. Undefined symbols outside this set
/// still fail the link (fail closed).
const LIBC_IMPORTS: &[&str] = &["dlclose", "dlerror", "dlopen", "dlsym", "longjmp", "setjmp"];

fn is_libc_import(name: &str) -> bool {
    LIBC_IMPORTS.contains(&name)
}

/// Look up an explicitly declared import binding (`extern fn`, v0.6.1/v0.6.2).
/// `Ok(None)` means the symbol was not declared; `Ok(Some(None))` binds it to
/// the platform system library; `Ok(Some(Some(lib)))` binds it to a named
/// third-party library. A symbol declared against two different libraries is
/// rejected.
fn declared_import_library(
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
                let left = previous
                    .library
                    .as_deref()
                    .unwrap_or(LIBC_SONAME);
                let right = binding.library.as_deref().unwrap_or(LIBC_SONAME);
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

/// Link the configured inputs, dispatching on the target triple.
///
/// v0.6.4: output format is driven by `--target` ([`crate::target::TargetSpec`])
/// rather than the host platform, so a Linux ELF or Windows PE image can be
/// produced from either host.
pub fn link(options: &LinkOptions) -> Result<LinkSummary, String> {
    if options.target.is_empty() {
        return link_elf(options);
    }
    let spec = crate::target::TargetSpec::parse(&options.target)?;
    if spec.is_windows() {
        return pe::link(options);
    }
    link_elf(options)
}

/// Link the configured inputs into an ELF64 executable or shared object.
fn link_elf(options: &LinkOptions) -> Result<LinkSummary, String> {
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
            let mut members: Vec<ArchiveMemberObject> = read_archive(&bytes)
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
            require_elf(&object, path)?;
            loaded.push(LoadedObject {
                origin: path.display().to_string(),
                object,
            });
        }
    }

    // Objects listed on the command line come first; archive members appended
    // below are internal to the link and never exported from a shared object.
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

    let entry = if options.shared {
        options.entry.clone()
    } else {
        Some(
            options
                .entry
                .clone()
                .unwrap_or_else(|| "_start".to_string()),
        )
    };

    // Pull archive members until every needed symbol is defined.
    let mut requested_exports: Vec<String> = options.exports.clone();
    requested_exports.sort();
    requested_exports.dedup();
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

    let mut needed = collect_needed(entry.as_deref(), &loaded);
    if options.shared {
        needed.extend(requested_exports.iter().cloned());
    }
    let missing: Vec<String> = needed
        .into_iter()
        .filter(|name| !defined.contains_key(name))
        .collect();
    let mut dynamic_imports: Vec<String> = Vec::new();
    let mut needed_libraries: BTreeSet<String> = BTreeSet::new();
    let mut hard_missing: Vec<String> = Vec::new();
    for name in missing {
        if is_libc_import(&name) {
            dynamic_imports.push(name);
            needed_libraries.insert(LIBC_SONAME.to_string());
            continue;
        }
        let declared_library = declared_import_library(options, &name)?;
        match declared_library {
            Some(library) => {
                dynamic_imports.push(name);
                needed_libraries.insert(
                    library.unwrap_or_else(|| LIBC_SONAME.to_string()),
                );
            }
            None => hard_missing.push(name),
        }
    }
    if !hard_missing.is_empty() {
        return Err(format!("undefined symbol: {}", hard_missing.join(", ")));
    }
    let libraries: Vec<String> = needed_libraries.into_iter().collect();
    let dynamic = !dynamic_imports.is_empty();
    let shared_exports: Vec<String> = if options.shared {
        let mut names: std::collections::BTreeSet<String> = defined
            .iter()
            .filter(|(_, location)| location.object < input_object_count)
            .map(|(name, _)| name.clone())
            .collect();
        // Runtime ABI helpers requested by cdylib code generation live in
        // archive members; they are exported explicitly without exposing any
        // other internal runtime symbol (M22G).
        for name in &requested_exports {
            if defined.contains_key(name) {
                names.insert(name.clone());
            }
        }
        names.into_iter().collect()
    } else {
        Vec::new()
    };
    if options.shared && shared_exports.is_empty() {
        return Err(
            "shared object has no exported symbols (no global definitions in the input objects)"
                .to_string(),
        );
    }

    // Merge input sections into `.text` / `.rodata` / `.data`.
    let mut outputs = [
        OutputSection {
            data: Vec::new(),
            align: 1,
            vaddr: 0,
            offset: 0,
        },
        OutputSection {
            data: Vec::new(),
            align: 1,
            vaddr: 0,
            offset: 0,
        },
        OutputSection {
            data: Vec::new(),
            align: 1,
            vaddr: 0,
            offset: 0,
        },
    ];
    // placements[object][section] = (output section index, byte offset)
    let mut placements: Vec<Vec<Option<(usize, u64)>>> = Vec::with_capacity(loaded.len());
    for loaded_object in &loaded {
        let object = &loaded_object.object;
        let mut placement = vec![None; object.sections.len()];
        for section_index in object.ordered_sections() {
            let section = &object.sections[section_index];
            let Some(output_index) = output_index_for_kind(section.kind) else {
                continue;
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

    // Merge file-only sections (`.debug_*`, `.eh_frame`) by name. They are not
    // loaded into memory; `tess-link` patches address operands with the final
    // virtual addresses and writes them after the load segments.
    let mut extras: Vec<ExtraSection> = Vec::new();
    let mut extra_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra_placements: Vec<Vec<Option<(usize, u64)>>> = Vec::with_capacity(loaded.len());
    for loaded_object in &loaded {
        let object = &loaded_object.object;
        let mut placement = vec![None; object.sections.len()];
        for section_index in object.ordered_sections() {
            let section = &object.sections[section_index];
            if !matches!(section.kind, SectionKind::Debug | SectionKind::EhFrame) {
                continue;
            }
            let extra = match extra_index.get(&section.name) {
                Some(index) => *index,
                None => {
                    extras.push(ExtraSection {
                        name: section.name.clone(),
                        align: 1,
                        data: Vec::new(),
                    });
                    let index = extras.len() - 1;
                    extra_index.insert(section.name.clone(), index);
                    index
                }
            };
            let output = &mut extras[extra];
            let align = section.align.max(1);
            output.align = output.align.max(align);
            let offset = align_up(output.data.len() as u64, align);
            output.data.resize(offset as usize, 0);
            placement[section_index] = Some((extra, offset));
            output.data.extend_from_slice(&section.data);
        }
        extra_placements.push(placement);
    }

    // Count the absolute 64-bit sites that need `R_X86_64_RELATIVE` in a
    // shared object before the tables are reserved.
    let rela_dyn_count = if options.shared {
        let mut count = 0u64;
        for (object_index, loaded_object) in loaded.iter().enumerate() {
            for section_index in 0..loaded_object.object.sections.len() {
                if placements[object_index][section_index].is_none() {
                    continue;
                }
                let section = &loaded_object.object.sections[section_index];
                count += section
                    .relocs
                    .iter()
                    .filter(|reloc| reloc.kind == RelocKind::Abs64)
                    .count() as u64;
            }
        }
        count
    } else {
        0
    };

    // Reserve dynamic tables before layout. Address-dependent fields are filled
    // once segment addresses are known.
    let dynamic_tables = if dynamic && !options.shared {
        Some(prepare_dynamic_tables(
            &mut outputs,
            &dynamic_imports,
            &libraries,
        ))
    } else {
        None
    };
    let shared_tables = if options.shared {
        Some(prepare_shared_tables(
            &mut outputs,
            &shared_exports,
            &dynamic_imports,
            &libraries,
            rela_dyn_count,
        ))
    } else {
        None
    };

    // Lay out segments: header, then page-aligned RX / R / RW segments. Shared
    // objects use a zero base so the loader supplies the load bias.
    let base_address = if options.shared { 0 } else { BASE_ADDRESS };
    let text_size = outputs[0].data.len() as u64;
    let rodata_size = outputs[1].data.len() as u64;
    let data_size = outputs[2].data.len() as u64;
    let load_count = (!outputs[0].data.is_empty()) as u64
        + (!outputs[1].data.is_empty()) as u64
        + (!outputs[2].data.is_empty()) as u64;
    let phnum = if options.shared {
        load_count + 3 // header PT_LOAD + PT_DYNAMIC + PT_GNU_STACK
    } else {
        load_count + 1 + (dynamic_tables.is_some() as u64) * 3 // header PT_LOAD + PT_INTERP + PT_DYNAMIC + PT_GNU_STACK
    };
    let mut cursor = align_up(64 + phnum * 56, PAGE);
    if text_size > 0 {
        outputs[0].offset = cursor;
        outputs[0].vaddr = base_address + cursor;
        cursor = align_up(cursor + text_size, PAGE);
    }
    if rodata_size > 0 {
        outputs[1].offset = cursor;
        outputs[1].vaddr = base_address + cursor;
        cursor = align_up(cursor + rodata_size, PAGE);
    }
    if data_size > 0 {
        outputs[2].offset = cursor;
        outputs[2].vaddr = base_address + cursor;
    }

    // Section indices of the mapped output sections, used as `st_shndx` for
    // exported dynamic symbols.
    let mut output_section_index = [0u16; 3];
    let mut next_section = 1u16;
    for (index, output) in outputs.iter().enumerate() {
        if !output.data.is_empty() {
            output_section_index[index] = next_section;
            next_section += 1;
        }
    }

    // Fill the dynamic tables and PLT stubs now that addresses are known.
    let plt_addresses = if let Some(tables) = &shared_tables {
        finalize_shared_tables(
            &mut outputs,
            tables,
            &defined,
            &placements,
            output_section_index,
        )?
    } else if let Some(tables) = &dynamic_tables {
        finalize_dynamic_tables(&mut outputs, tables)?
    } else {
        BTreeMap::new()
    };

    // Resolve symbol addresses and apply relocations. Shared objects collect
    // absolute 64-bit sites into `.rela.dyn` (`R_X86_64_RELATIVE`).
    let mut relative_relocations: Vec<(u64, u64)> = Vec::new();
    for (object_index, loaded_object) in loaded.iter().enumerate() {
        for section_index in 0..loaded_object.object.sections.len() {
            let Some(&Some((output_index, base_offset))) =
                placements[object_index].get(section_index)
            else {
                continue;
            };
            let section = &loaded_object.object.sections[section_index];
            for reloc in &section.relocs {
                let address = match resolve_address(
                    &reloc.symbol,
                    object_index,
                    &loaded,
                    &placements,
                    &outputs,
                    &defined,
                ) {
                    Some(address) => address,
                    None => match plt_addresses.get(&reloc.symbol) {
                        Some(address)
                            if matches!(reloc.kind, RelocKind::Pc32 | RelocKind::Plt32) =>
                        {
                            *address
                        }
                        Some(_) => {
                            return Err(format!(
                                "dynamic import `{}` referenced by a data relocation in {} (only call-site imports are supported)",
                                reloc.symbol, loaded_object.origin
                            ));
                        }
                        None => {
                            return Err(format!(
                                "undefined symbol `{}` referenced by {}",
                                reloc.symbol, loaded_object.origin
                            ));
                        }
                    },
                };
                let place = output_index_check(output_index)?;
                let output = &mut outputs[place];
                let patch_offset = base_offset
                    .checked_add(reloc.offset)
                    .ok_or_else(|| "relocation offset overflow".to_string())?;
                let patch = patch_offset as usize;
                let value = match reloc.kind {
                    RelocKind::Pc32 | RelocKind::Plt32 => {
                        let p = output.vaddr + patch_offset;
                        let displacement = address as i64 + reloc.addend - p as i64;
                        let narrow = i32::try_from(displacement).map_err(|_| {
                            format!(
                                "relocation overflow for `{}` in {}: {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin, displacement
                            )
                        })?;
                        narrow as i64 as u64
                    }
                    RelocKind::Abs64 => {
                        if options.shared {
                            relative_relocations.push((
                                output.vaddr + patch_offset,
                                address.wrapping_add(reloc.addend as u64),
                            ));
                        }
                        address.wrapping_add(reloc.addend as u64)
                    }
                    RelocKind::Abs32 | RelocKind::Abs32Nb => {
                        if options.shared {
                            return Err(format!(
                                "absolute 32-bit relocation for `{}` in {} is not supported in shared objects",
                                reloc.symbol, loaded_object.origin
                            ));
                        }
                        let absolute = address as i64 + reloc.addend;
                        u32::try_from(absolute).map_err(|_| {
                            format!(
                                "relocation overflow for `{}` in {}: {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin, absolute
                            )
                        })? as u64
                    }
                    RelocKind::SecRel => {
                        return Err(format!(
                            "unsupported relocation kind SECREL for `{}` in {}",
                            reloc.symbol, loaded_object.origin
                        ));
                    }
                };
                write_patched(&mut output.data, patch, reloc.kind, value, &reloc.symbol)?;
            }
        }
    }

    // Resolve relocations inside file-only sections against the final
    // addresses computed above.
    for (object_index, loaded_object) in loaded.iter().enumerate() {
        for section_index in 0..loaded_object.object.sections.len() {
            let Some(&Some((extra_index, base_offset))) =
                extra_placements[object_index].get(section_index)
            else {
                continue;
            };
            let section = &loaded_object.object.sections[section_index];
            let extra = &mut extras[extra_index];
            for reloc in &section.relocs {
                let patch_offset = base_offset
                    .checked_add(reloc.offset)
                    .ok_or_else(|| "debug relocation offset overflow".to_string())?;
                let value = match reloc.kind {
                    RelocKind::SecRel => {
                        // Section-relative references between file-only debug
                        // sections (`.debug_info` -> `.debug_loc`, v0.5 M22W).
                        let offset = resolve_extra_offset(
                            &reloc.symbol,
                            object_index,
                            &loaded,
                            &extra_placements,
                        )
                        .ok_or_else(|| {
                            format!(
                                "undefined symbol `{}` referenced by debug section {} in {}",
                                reloc.symbol, section.name, loaded_object.origin
                            )
                        })?;
                        let value = offset as i64 + reloc.addend;
                        u32::try_from(value).map_err(|_| {
                            format!(
                                "section-relative relocation for `{}` in {} does not fit in 32 bits",
                                reloc.symbol, loaded_object.origin
                            )
                        })? as u64
                    }
                    _ => {
                        let address = resolve_address(
                            &reloc.symbol,
                            object_index,
                            &loaded,
                            &placements,
                            &outputs,
                            &defined,
                        )
                        .ok_or_else(|| {
                            format!(
                                "undefined symbol `{}` referenced by debug section {} in {}",
                                reloc.symbol, section.name, loaded_object.origin
                            )
                        })?;
                        match reloc.kind {
                            RelocKind::Abs64 => address.wrapping_add(reloc.addend as u64),
                            RelocKind::Pc32 | RelocKind::Plt32 => {
                                // File-only sections have no virtual address;
                                // use the section-relative field offset as the
                                // encoding origin, matching a reader that
                                // treats the section address as zero
                                // (`.eh_frame` FDEs only).
                                let displacement =
                                    address as i64 + reloc.addend - patch_offset as i64;
                                i32::try_from(displacement).map_err(|_| {
                                    format!(
                                        "relocation overflow for `{}` in {}",
                                        reloc.symbol, loaded_object.origin
                                    )
                                })? as i64 as u64
                            }
                            _ => {
                                return Err(format!(
                                    "unsupported relocation kind in debug section {}",
                                    section.name
                                ));
                            }
                        }
                    }
                };
                write_patched(
                    &mut extra.data,
                    patch_offset as usize,
                    reloc.kind,
                    value,
                    &reloc.symbol,
                )?;
            }
        }
    }

    // Fill `.rela.dyn` for shared objects once all absolute sites are known.
    if let Some(tables) = &shared_tables {
        if tables.rela_dyn_count != relative_relocations.len() as u64 {
            return Err("internal: relative relocation count mismatch".to_string());
        }
        if !relative_relocations.is_empty() {
            relative_relocations.sort_by_key(|(offset, _)| *offset);
            let mut rela = vec![0u8; 24 * relative_relocations.len()];
            for (index, (offset, addend)) in relative_relocations.iter().enumerate() {
                let at = 24 * index;
                put_u64(&mut rela, at, *offset);
                put_u64(&mut rela, at + 8, R_X86_64_RELATIVE); // symbol index 0
                put_u64(&mut rela, at + 16, *addend);
            }
            write_at(&mut outputs[1].data, tables.rela_dyn_offset, &rela)?;
        }
    }

    let entry_address = match &entry {
        Some(symbol) => defined
            .get(symbol)
            .and_then(|location| {
                let (output_index, offset) = placements[location.object][location.section]?;
                Some(outputs[output_index].vaddr + offset + location.value)
            })
            .ok_or_else(|| format!("undefined entry symbol `{symbol}`"))?,
        None => 0,
    };

    let mut segments = Vec::new();
    for (index, output) in outputs.iter().enumerate() {
        if output.data.is_empty() {
            continue;
        }
        let flags = match index {
            0 => elf::PF_R | elf::PF_X,
            1 => elf::PF_R,
            _ => elf::PF_R | elf::PF_W,
        };
        segments.push(elf::LoadSegment {
            offset: output.offset,
            vaddr: output.vaddr,
            filesz: output.data.len() as u64,
            memsz: output.data.len() as u64,
            flags,
            data: output.data.clone(),
        });
    }

    let file_sections: Vec<elf::FileSection> = extras
        .iter()
        .map(|extra| elf::FileSection {
            name: extra.name.clone(),
            align: extra.align.max(1),
            data: extra.data.clone(),
        })
        .collect();
    let image = if let Some(tables) = &shared_tables {
        if !file_sections.is_empty() {
            return Err(
                "debug/unwind sections are not supported in shared objects yet".to_string(),
            );
        }
        let has_imports = !tables.imports.is_empty();
        let load_sections = outputs
            .iter()
            .filter(|output| !output.data.is_empty())
            .count() as u32;
        let dynsym_index = 1 + load_sections + 1;
        let dynstr_index = dynsym_index + 1;

        let mut specs: Vec<elf::SectionSpec> = Vec::new();
        for (index, output) in outputs.iter().enumerate() {
            if output.data.is_empty() {
                continue;
            }
            let (name, flags, align) = match index {
                0 => (".text", 0x6u64, 16u64),
                1 => (".rodata", 0x2u64, 8u64),
                _ => (".data", 0x3u64, 8u64),
            };
            specs.push(elf::SectionSpec {
                name: name.to_string(),
                sh_type: 1, // SHT_PROGBITS
                sh_flags: flags,
                addr: output.vaddr,
                offset: output.offset,
                size: output.data.len() as u64,
                link: 0,
                info: 0,
                align,
                entsize: 0,
            });
        }
        specs.push(elf::SectionSpec {
            name: ".dynamic".to_string(),
            sh_type: 6, // SHT_DYNAMIC
            sh_flags: 0x2,
            addr: outputs[1].vaddr + tables.dynamic_offset,
            offset: outputs[1].offset + tables.dynamic_offset,
            size: 16 * tables.dynamic_count,
            link: dynstr_index,
            info: 0,
            align: 8,
            entsize: 16,
        });
        specs.push(elf::SectionSpec {
            name: ".dynsym".to_string(),
            sh_type: 11, // SHT_DYNSYM
            sh_flags: 0x2,
            addr: outputs[1].vaddr + tables.dynsym_offset,
            offset: outputs[1].offset + tables.dynsym_offset,
            size: 24 * tables.dynsym_count,
            link: dynstr_index,
            info: 1,
            align: 8,
            entsize: 24,
        });
        specs.push(elf::SectionSpec {
            name: ".dynstr".to_string(),
            sh_type: 3, // SHT_STRTAB
            sh_flags: 0x2,
            addr: outputs[1].vaddr + tables.dynstr_offset,
            offset: outputs[1].offset + tables.dynstr_offset,
            size: tables.dynstr_len,
            link: 0,
            info: 0,
            align: 1,
            entsize: 0,
        });
        specs.push(elf::SectionSpec {
            name: ".hash".to_string(),
            sh_type: 5, // SHT_HASH
            sh_flags: 0x2,
            addr: outputs[1].vaddr + tables.hash_offset,
            offset: outputs[1].offset + tables.hash_offset,
            size: 4 * (2 + HASH_BUCKETS + tables.dynsym_count),
            link: dynsym_index,
            info: 0,
            align: 4,
            entsize: 4,
        });
        if has_imports {
            specs.push(elf::SectionSpec {
                name: ".rela.plt".to_string(),
                sh_type: 4, // SHT_RELA
                sh_flags: 0x2,
                addr: outputs[1].vaddr + tables.rela_plt_offset,
                offset: outputs[1].offset + tables.rela_plt_offset,
                size: 24 * tables.imports.len() as u64,
                link: dynsym_index,
                info: 0,
                align: 8,
                entsize: 24,
            });
        }
        if tables.rela_dyn_count > 0 {
            specs.push(elf::SectionSpec {
                name: ".rela.dyn".to_string(),
                sh_type: 4, // SHT_RELA
                sh_flags: 0x2,
                addr: outputs[1].vaddr + tables.rela_dyn_offset,
                offset: outputs[1].offset + tables.rela_dyn_offset,
                size: 24 * tables.rela_dyn_count,
                link: dynsym_index,
                info: 0,
                align: 8,
                entsize: 24,
            });
        }
        elf::write_shared_object(
            entry_address,
            &segments,
            elf::AuxRegion {
                offset: outputs[1].offset + tables.dynamic_offset,
                vaddr: outputs[1].vaddr + tables.dynamic_offset,
                filesz: 16 * tables.dynamic_count,
            },
            &specs,
        )?
    } else {
        match &dynamic_tables {
            Some(tables) => elf::write_dynamic_executable_with_sections(
                entry_address,
                &segments,
                BASE_ADDRESS,
                elf::AuxRegion {
                    offset: outputs[1].offset + tables.interp_offset,
                    vaddr: outputs[1].vaddr + tables.interp_offset,
                    filesz: INTERP_PATH.len() as u64,
                },
                elf::AuxRegion {
                    offset: outputs[1].offset + tables.dynamic_offset,
                    vaddr: outputs[1].vaddr + tables.dynamic_offset,
                    filesz: 16 * tables.dynamic_count,
                },
                &file_sections,
            )?,
            None => elf::write_executable_with_sections(entry_address, &segments, &file_sections)?,
        }
    };
    if let Some(parent) = options.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }
    fs::write(&options.output, image)
        .map_err(|error| format!("cannot write {}: {error}", options.output.display()))?;
    make_executable(&options.output)?;

    let mut symbols: Vec<(String, u64)> = defined
        .iter()
        .filter_map(|(name, location)| {
            let (output_index, offset) = placements[location.object][location.section]?;
            Some((
                name.clone(),
                outputs[output_index].vaddr + offset + location.value,
            ))
        })
        .collect();
    symbols.sort_by(|left, right| left.0.cmp(&right.0));

    Ok(LinkSummary {
        entry: entry.unwrap_or_default(),
        entry_address,
        text_size,
        rodata_size,
        data_size,
        symbols,
        dynamic_imports,
        shared: options.shared,
        exports: shared_exports,
    })
}

/// Reserve the dynamic table regions inside the output sections.
fn prepare_dynamic_tables(
    outputs: &mut [OutputSection],
    imports: &[String],
    libraries: &[String],
) -> DynamicTables {
    let count = imports.len() as u64;
    let dynamic_count = 9 + libraries.len() as u64 + 1;

    let text = &mut outputs[0];
    let plt_offset = align_up(text.data.len() as u64, 16);
    // PLT0 plus one lazy stub per import.
    text.data
        .resize((plt_offset + (count + 1) * 16) as usize, 0);
    text.align = text.align.max(16);

    let ro = &mut outputs[1];
    let interp_offset = ro.data.len() as u64;
    ro.data.extend_from_slice(INTERP_PATH);

    let mut dynstr: Vec<u8> = vec![0];
    let mut name_offsets = Vec::with_capacity(imports.len());
    for name in imports {
        name_offsets.push(dynstr.len() as u32);
        dynstr.extend_from_slice(name.as_bytes());
        dynstr.push(0);
    }
    let mut library_name_offsets = Vec::with_capacity(libraries.len());
    for library in libraries {
        library_name_offsets.push(dynstr.len() as u32);
        dynstr.extend_from_slice(library.as_bytes());
        dynstr.push(0);
    }

    let dynstr_offset = ro.data.len() as u64;
    let dynstr_len = dynstr.len() as u64;
    ro.data.extend_from_slice(&dynstr);

    let dynsym_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((dynsym_offset + 24 * (count + 1)) as usize, 0);

    let rela_offset = align_up(ro.data.len() as u64, 8);
    ro.data.resize((rela_offset + 24 * count) as usize, 0);

    let hash_offset = align_up(ro.data.len() as u64, 4);
    ro.data.resize(
        (hash_offset + 4 * (2 + HASH_BUCKETS + count + 1)) as usize,
        0,
    );

    let dynamic_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((dynamic_offset + 16 * dynamic_count) as usize, 0);
    ro.align = ro.align.max(8);

    let data = &mut outputs[2];
    let got_offset = align_up(data.data.len() as u64, 8);
    data.data
        .resize((got_offset + 8 * (GOT_RESERVED + count)) as usize, 0);
    data.align = data.align.max(8);

    DynamicTables {
        imports: imports.to_vec(),
        plt_offset,
        interp_offset,
        dynstr_offset,
        dynstr_len,
        dynsym_offset,
        rela_offset,
        hash_offset,
        dynamic_offset,
        got_offset,
        name_offsets,
        library_name_offsets,
        dynamic_count,
    }
}

/// Fill the dynamic tables and PLT/GOT once segment addresses are known.
fn finalize_dynamic_tables(
    outputs: &mut [OutputSection],
    tables: &DynamicTables,
) -> Result<BTreeMap<String, u64>, String> {
    let imports = &tables.imports;
    let count = imports.len() as u64;
    let dynstr_vaddr = outputs[1].vaddr + tables.dynstr_offset;
    let dynsym_vaddr = outputs[1].vaddr + tables.dynsym_offset;
    let rela_vaddr = outputs[1].vaddr + tables.rela_offset;
    let hash_vaddr = outputs[1].vaddr + tables.hash_offset;
    let got_base = outputs[2].vaddr + tables.got_offset;

    // `.dynsym`: a null entry followed by one undefined function per import.
    let mut dynsym = vec![0u8; (24 * (count + 1)) as usize];
    for (index, name_offset) in tables.name_offsets.iter().enumerate() {
        let at = 24 * (index + 1);
        put_u32(&mut dynsym, at, *name_offset);
        dynsym[at + 4] = 0x12; // STB_GLOBAL | STT_FUNC
    }
    write_at(&mut outputs[1].data, tables.dynsym_offset, &dynsym)?;

    // `.rela.plt`: one R_X86_64_JUMP_SLOT per import, resolving a GOT slot.
    let mut rela = vec![0u8; (24 * count) as usize];
    for index in 0..imports.len() {
        let at = 24 * index;
        put_u64(&mut rela, at, got_base + 8 * (GOT_RESERVED + index as u64));
        put_u64(
            &mut rela,
            at + 8,
            ((index as u64 + 1) << 32) | R_X86_64_JUMP_SLOT,
        );
    }
    write_at(&mut outputs[1].data, tables.rela_offset, &rela)?;

    // SysV `.hash`: DT_HASH bucket/chain tables for dynamic symbol lookup.
    let mut buckets = vec![0u32; HASH_BUCKETS as usize];
    let mut chains = vec![0u32; imports.len() + 1];
    for (index, name) in imports.iter().enumerate() {
        let symbol = index as u32 + 1;
        let bucket = (elf_hash(name) % HASH_BUCKETS as u32) as usize;
        chains[symbol as usize] = buckets[bucket];
        buckets[bucket] = symbol;
    }
    let mut hash = vec![0u8; (4 * (2 + HASH_BUCKETS + count + 1)) as usize];
    put_u32(&mut hash, 0, HASH_BUCKETS as u32);
    put_u32(&mut hash, 4, imports.len() as u32 + 1);
    for (index, value) in buckets.iter().enumerate() {
        put_u32(&mut hash, 8 + 4 * index, *value);
    }
    let chain_at = 8 + 4 * HASH_BUCKETS as usize;
    for (index, value) in chains.iter().enumerate() {
        put_u32(&mut hash, chain_at + 4 * index, *value);
    }
    write_at(&mut outputs[1].data, tables.hash_offset, &hash)?;

    // `.dynamic`: names the required libraries (sorted DT_NEEDED entries) and
    // describes the lazy PLT relocation table.
    let mut entries: Vec<(u64, u64)> = Vec::with_capacity(tables.dynamic_count as usize);
    for offset in &tables.library_name_offsets {
        entries.push((DT_NEEDED, *offset as u64));
    }
    entries.extend([
        (DT_HASH, hash_vaddr),
        (DT_STRTAB, dynstr_vaddr),
        (DT_SYMTAB, dynsym_vaddr),
        (DT_STRSZ, tables.dynstr_len),
        (DT_SYMENT, 24),
        (DT_PLTGOT, got_base),
        (DT_JMPREL, rela_vaddr),
        (DT_PLTRELSZ, 24 * count),
        (DT_PLTREL, DT_RELA),
        (DT_NULL, 0),
    ]);
    if entries.len() as u64 != tables.dynamic_count {
        return Err("internal: dynamic entry count mismatch".to_string());
    }
    let mut dynamic = vec![0u8; (16 * tables.dynamic_count) as usize];
    for (index, (tag, value)) in entries.iter().enumerate() {
        put_u64(&mut dynamic, 16 * index, *tag);
        put_u64(&mut dynamic, 16 * index + 8, *value);
    }
    write_at(&mut outputs[1].data, tables.dynamic_offset, &dynamic)?;

    let dynamic_vaddr = outputs[1].vaddr + tables.dynamic_offset;
    write_lazy_plt(
        outputs,
        tables.plt_offset,
        tables.got_offset,
        got_base,
        dynamic_vaddr,
        imports,
    )
}

/// Write the lazy PLT (`PLT0` plus one stub per import) and initialize the GOT.
///
/// Each stub jumps through its GOT slot to the following `push`, pushes its
/// `.rela.plt` index and jumps to `PLT0`, which tail-calls the loader resolver
/// through `GOT[1]`/`GOT[2]`. The loader fills those two slots; for `ET_DYN`
/// output it also adds the load bias to the initial GOT values.
fn write_lazy_plt(
    outputs: &mut [OutputSection],
    plt_offset: u64,
    got_offset: u64,
    got_base: u64,
    dynamic_vaddr: u64,
    imports: &[String],
) -> Result<BTreeMap<String, u64>, String> {
    if imports.is_empty() {
        return Ok(BTreeMap::new());
    }

    let plt_base = outputs[0].vaddr + plt_offset;

    // GOT[0] = &_DYNAMIC; the loader owns GOT[1] (link map) and GOT[2]
    // (resolver), which stay zero in the reserved region.
    write_at(
        &mut outputs[2].data,
        got_offset,
        &dynamic_vaddr.to_le_bytes(),
    )?;

    // PLT0: push GOT[1]; jmp *GOT[2]; nopl 0(%rax).
    let mut plt0 = [0x90u8; 16];
    plt0[0] = 0xff;
    plt0[1] = 0x35;
    let push_disp = i32::try_from((got_base + 8) as i64 - (plt_base + 6) as i64)
        .map_err(|_| "PLT0 GOT[1] displacement does not fit in 32 bits".to_string())?;
    plt0[2..6].copy_from_slice(&push_disp.to_le_bytes());
    plt0[6] = 0xff;
    plt0[7] = 0x25;
    let jump_disp = i32::try_from((got_base + 16) as i64 - (plt_base + 12) as i64)
        .map_err(|_| "PLT0 GOT[2] displacement does not fit in 32 bits".to_string())?;
    plt0[8..12].copy_from_slice(&jump_disp.to_le_bytes());
    plt0[12..16].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
    write_at(&mut outputs[0].data, plt_offset, &plt0)?;

    let mut plt_addresses = BTreeMap::new();
    for (index, name) in imports.iter().enumerate() {
        let entry = plt_base + 16 * (index as u64 + 1);
        let slot = got_base + 8 * (GOT_RESERVED + index as u64);

        // jmp *GOT slot; push reloc index; jmp PLT0.
        let mut stub = [0u8; 16];
        stub[0] = 0xff;
        stub[1] = 0x25;
        let slot_disp = i32::try_from(slot as i64 - (entry + 6) as i64)
            .map_err(|_| format!("PLT displacement for `{name}` does not fit in 32 bits"))?;
        stub[2..6].copy_from_slice(&slot_disp.to_le_bytes());
        stub[6] = 0x68;
        stub[7..11].copy_from_slice(&(index as u32).to_le_bytes());
        stub[11] = 0xe9;
        let plt0_disp = i32::try_from(plt_base as i64 - (entry + 16) as i64)
            .map_err(|_| format!("PLT0 jump for `{name}` does not fit in 32 bits"))?;
        stub[12..16].copy_from_slice(&plt0_disp.to_le_bytes());
        write_at(
            &mut outputs[0].data,
            plt_offset + 16 * (index as u64 + 1),
            &stub,
        )?;

        // Until the resolver rewrites the slot, it points at the `push`
        // instruction that follows the stub's initial indirect jump.
        write_at(
            &mut outputs[2].data,
            got_offset + 8 * (GOT_RESERVED + index as u64),
            &(entry + 6).to_le_bytes(),
        )?;

        plt_addresses.insert(name.clone(), entry);
    }

    Ok(plt_addresses)
}

/// Reserve the M22F shared-object dynamic tables inside the output sections.
fn prepare_shared_tables(
    outputs: &mut [OutputSection],
    exports: &[String],
    imports: &[String],
    libraries: &[String],
    rela_dyn_count: u64,
) -> SharedTables {
    let export_count = exports.len() as u64;
    let import_count = imports.len() as u64;

    let plt_offset = align_up(outputs[0].data.len() as u64, 16);
    // PLT0 plus one lazy stub per import; objects without imports need none.
    let plt_slots = if import_count > 0 {
        import_count + 1
    } else {
        0
    };
    outputs[0]
        .data
        .resize((plt_offset + 16 * plt_slots) as usize, 0);
    outputs[0].align = outputs[0].align.max(16);

    let mut dynstr: Vec<u8> = vec![0];
    let mut export_name_offsets = Vec::with_capacity(exports.len());
    for name in exports {
        export_name_offsets.push(dynstr.len() as u32);
        dynstr.extend_from_slice(name.as_bytes());
        dynstr.push(0);
    }
    let mut import_name_offsets = Vec::with_capacity(imports.len());
    for name in imports {
        import_name_offsets.push(dynstr.len() as u32);
        dynstr.extend_from_slice(name.as_bytes());
        dynstr.push(0);
    }
    let mut library_name_offsets = Vec::with_capacity(libraries.len());
    for library in libraries {
        library_name_offsets.push(dynstr.len() as u32);
        dynstr.extend_from_slice(library.as_bytes());
        dynstr.push(0);
    }

    let ro = &mut outputs[1];
    let dynstr_offset = ro.data.len() as u64;
    let dynstr_len = dynstr.len() as u64;
    ro.data.extend_from_slice(&dynstr);

    let dynsym_count = 1 + export_count + import_count;
    let dynsym_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((dynsym_offset + 24 * dynsym_count) as usize, 0);

    let rela_plt_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((rela_plt_offset + 24 * import_count) as usize, 0);

    let rela_dyn_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((rela_dyn_offset + 24 * rela_dyn_count) as usize, 0);

    let hash_offset = align_up(ro.data.len() as u64, 4);
    ro.data.resize(
        (hash_offset + 4 * (2 + HASH_BUCKETS + dynsym_count)) as usize,
        0,
    );

    // Base entries (5) + DT_NULL, plus one DT_NEEDED per required library,
    // plus the lazy PLT tags when imports exist, plus DT_RELA/DT_RELASZ/
    // DT_RELAENT for relative relocations.
    let dynamic_count = 6
        + libraries.len() as u64
        + if import_count > 0 { 4 } else { 0 }
        + if rela_dyn_count > 0 { 3 } else { 0 };
    let dynamic_offset = align_up(ro.data.len() as u64, 8);
    ro.data
        .resize((dynamic_offset + 16 * dynamic_count) as usize, 0);
    ro.align = ro.align.max(8);

    let got_offset = align_up(outputs[2].data.len() as u64, 8);
    if import_count > 0 {
        outputs[2]
            .data
            .resize((got_offset + 8 * (GOT_RESERVED + import_count)) as usize, 0);
        outputs[2].align = outputs[2].align.max(8);
    }

    SharedTables {
        imports: imports.to_vec(),
        exports: exports.to_vec(),
        plt_offset,
        dynstr_offset,
        dynstr_len,
        dynsym_offset,
        dynsym_count,
        rela_plt_offset,
        rela_dyn_offset,
        rela_dyn_count,
        hash_offset,
        dynamic_offset,
        dynamic_count,
        got_offset,
        export_name_offsets,
        import_name_offsets,
        library_name_offsets,
    }
}

/// Fill the M22F shared-object dynamic tables once segment addresses are known.
fn finalize_shared_tables(
    outputs: &mut [OutputSection],
    tables: &SharedTables,
    defined: &BTreeMap<String, SymbolLocation>,
    placements: &[Vec<Option<(usize, u64)>>],
    output_section_index: [u16; 3],
) -> Result<BTreeMap<String, u64>, String> {
    let export_count = tables.exports.len() as u64;
    let import_count = tables.imports.len() as u64;
    let dynstr_vaddr = outputs[1].vaddr + tables.dynstr_offset;
    let dynsym_vaddr = outputs[1].vaddr + tables.dynsym_offset;
    let rela_plt_vaddr = outputs[1].vaddr + tables.rela_plt_offset;
    let rela_dyn_vaddr = outputs[1].vaddr + tables.rela_dyn_offset;
    let hash_vaddr = outputs[1].vaddr + tables.hash_offset;
    let got_base = outputs[2].vaddr + tables.got_offset;

    // `.dynsym`: a null entry, then the exported definitions, then imports.
    let mut dynsym = vec![0u8; (24 * tables.dynsym_count) as usize];
    for (index, name) in tables.exports.iter().enumerate() {
        let location = defined
            .get(name)
            .ok_or_else(|| format!("internal: exported symbol `{name}` has no definition"))?;
        let (output_index, offset) = placements[location.object][location.section]
            .ok_or_else(|| format!("internal: exported symbol `{name}` has no placement"))?;
        let address = outputs[output_index].vaddr + offset + location.value;
        let at = 24 * (index + 1);
        put_u32(&mut dynsym, at, tables.export_name_offsets[index]);
        dynsym[at + 4] = 0x10 | if output_index == 0 { 2 } else { 1 }; // STB_GLOBAL + FUNC/OBJECT
        put_u16(&mut dynsym, at + 6, output_section_index[output_index]);
        put_u64(&mut dynsym, at + 8, address);
    }
    for (index, _name) in tables.imports.iter().enumerate() {
        let at = 24 * (export_count as usize + 1 + index);
        put_u32(&mut dynsym, at, tables.import_name_offsets[index]);
        dynsym[at + 4] = 0x12; // STB_GLOBAL | STT_FUNC
    }
    write_at(&mut outputs[1].data, tables.dynsym_offset, &dynsym)?;

    // `.rela.plt`: one R_X86_64_JUMP_SLOT per import.
    let mut rela_plt = vec![0u8; (24 * import_count) as usize];
    for index in 0..tables.imports.len() {
        let at = 24 * index;
        put_u64(
            &mut rela_plt,
            at,
            got_base + 8 * (GOT_RESERVED + index as u64),
        );
        let symbol = 1 + export_count + index as u64;
        put_u64(&mut rela_plt, at + 8, (symbol << 32) | R_X86_64_JUMP_SLOT);
    }
    write_at(&mut outputs[1].data, tables.rela_plt_offset, &rela_plt)?;

    // SysV `.hash` over every dynamic symbol (exports and imports).
    let mut buckets = vec![0u32; HASH_BUCKETS as usize];
    let mut chains = vec![0u32; tables.dynsym_count as usize];
    for index in 0..(export_count + import_count) {
        let name = if index < export_count {
            &tables.exports[index as usize]
        } else {
            &tables.imports[(index - export_count) as usize]
        };
        let symbol = index as u32 + 1;
        let bucket = (elf_hash(name) % HASH_BUCKETS as u32) as usize;
        chains[symbol as usize] = buckets[bucket];
        buckets[bucket] = symbol;
    }
    let mut hash = vec![0u8; (4 * (2 + HASH_BUCKETS + tables.dynsym_count)) as usize];
    put_u32(&mut hash, 0, HASH_BUCKETS as u32);
    put_u32(&mut hash, 4, tables.dynsym_count as u32);
    for (index, value) in buckets.iter().enumerate() {
        put_u32(&mut hash, 8 + 4 * index, *value);
    }
    let chain_at = 8 + 4 * HASH_BUCKETS as usize;
    for (index, value) in chains.iter().enumerate() {
        put_u32(&mut hash, chain_at + 4 * index, *value);
    }
    write_at(&mut outputs[1].data, tables.hash_offset, &hash)?;

    // `.dynamic`: describe the tables, required libraries and PLT relocations.
    let mut entries: Vec<(u64, u64)> = vec![
        (DT_HASH, hash_vaddr),
        (DT_STRTAB, dynstr_vaddr),
        (DT_SYMTAB, dynsym_vaddr),
        (DT_STRSZ, tables.dynstr_len),
        (DT_SYMENT, 24),
    ];
    for offset in &tables.library_name_offsets {
        entries.push((DT_NEEDED, *offset as u64));
    }
    if import_count > 0 {
        entries.push((DT_PLTGOT, got_base));
        entries.push((DT_JMPREL, rela_plt_vaddr));
        entries.push((DT_PLTRELSZ, 24 * import_count));
        entries.push((DT_PLTREL, DT_RELA));
    }
    if tables.rela_dyn_count > 0 {
        entries.push((DT_RELA, rela_dyn_vaddr));
        entries.push((DT_RELASZ, 24 * tables.rela_dyn_count));
        entries.push((DT_RELAENT, 24));
    }
    entries.push((DT_NULL, 0));
    if entries.len() as u64 != tables.dynamic_count {
        return Err("internal: shared dynamic entry count mismatch".to_string());
    }
    let mut dynamic = vec![0u8; (16 * tables.dynamic_count) as usize];
    for (index, (tag, value)) in entries.iter().enumerate() {
        put_u64(&mut dynamic, 16 * index, *tag);
        put_u64(&mut dynamic, 16 * index + 8, *value);
    }
    write_at(&mut outputs[1].data, tables.dynamic_offset, &dynamic)?;

    // Lazy PLT stubs jump through their GOT slot, push the relocation index and
    // tail-call PLT0; the loader resolves the slot on first use.
    let dynamic_vaddr = outputs[1].vaddr + tables.dynamic_offset;
    write_lazy_plt(
        outputs,
        tables.plt_offset,
        tables.got_offset,
        got_base,
        dynamic_vaddr,
        &tables.imports,
    )
}

fn elf_hash(name: &str) -> u32 {
    let mut hash: u32 = 0;
    for byte in name.bytes() {
        hash = (hash << 4).wrapping_add(byte as u32);
        let high = hash & 0xf000_0000;
        if high != 0 {
            hash ^= high >> 24;
        }
        hash &= !high;
    }
    hash
}

fn write_at(data: &mut [u8], offset: u64, bytes: &[u8]) -> Result<(), String> {
    let start = offset as usize;
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| "internal: dynamic table write overflow".to_string())?;
    if end > data.len() {
        return Err("internal: dynamic table write out of bounds".to_string());
    }
    data[start..end].copy_from_slice(bytes);
    Ok(())
}

fn put_u16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut [u8], at: usize, value: u64) {
    out[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Resolve a local symbol defined in a file-only debug section to its offset
/// inside the merged output section (v0.5 M22W). Used by `SecRel`
/// relocations such as `DW_AT_location`'s `.debug_loc` reference.
fn resolve_extra_offset(
    name: &str,
    object_index: usize,
    loaded: &[LoadedObject],
    extra_placements: &[Vec<Option<(usize, u64)>>],
) -> Option<u64> {
    let symbol = loaded[object_index]
        .object
        .symbols
        .iter()
        .find(|symbol| symbol.name == name && symbol.section.is_some())?;
    let section = symbol.section?;
    let (_, offset) = extra_placements[object_index][section]?;
    Some(offset + symbol.value)
}

fn resolve_address(
    name: &str,
    object_index: usize,
    loaded: &[LoadedObject],
    placements: &[Vec<Option<(usize, u64)>>],
    outputs: &[OutputSection],
    defined: &BTreeMap<String, SymbolLocation>,
) -> Option<u64> {
    let local = loaded[object_index]
        .object
        .symbols
        .iter()
        .find(|symbol| symbol.name == name && symbol.section.is_some())
        .and_then(|symbol| {
            let section = symbol.section?;
            let (output_index, offset) = placements[object_index][section]?;
            Some(outputs[output_index].vaddr + offset + symbol.value)
        });
    if local.is_some() {
        return local;
    }
    let location = defined.get(name)?;
    let (output_index, offset) = placements[location.object][location.section]?;
    Some(outputs[output_index].vaddr + offset + location.value)
}

fn validate_target(target: &str) -> Result<(), String> {
    if target.is_empty() {
        return Ok(());
    }
    if target != crate::target::LINUX_X86_64_TRIPLE {
        return Err(format!(
            "E4020: the ELF linker supports `{}` only (requested `{target}`)",
            crate::target::LINUX_X86_64_TRIPLE
        ));
    }
    Ok(())
}

fn parse_archive_member(path: &Path, member: ArchiveMember) -> Result<ArchiveMemberObject, String> {
    let object = ObjectFile::parse(&member.data)
        .map_err(|error| format!("{} ({}): {error}", path.display(), member.name))?;
    require_elf(&object, path)?;
    Ok(ArchiveMemberObject {
        name: member.name,
        object,
        included: false,
    })
}

fn require_elf(object: &ObjectFile, path: &Path) -> Result<(), String> {
    if object.format != ObjectFormat::Elf64 {
        return Err(format!(
            "{}: only ELF64 relocatable objects are supported by `tess-link` (M22A)",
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
        SectionKind::Rodata | SectionKind::Pdata | SectionKind::Xdata => Some(1),
        SectionKind::Data | SectionKind::Bss => Some(2),
        SectionKind::Debug
        | SectionKind::EhFrame
        | SectionKind::NoteGnuStack
        | SectionKind::Resource => None,
    }
}

fn output_index_check(index: usize) -> Result<usize, String> {
    if index >= 3 {
        return Err("internal: invalid output section index".to_string());
    }
    Ok(index)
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

fn align_up(value: u64, align: u64) -> u64 {
    if align <= 1 {
        value
    } else {
        (value + align - 1) & !(align - 1)
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("cannot stat {}: {error}", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}
