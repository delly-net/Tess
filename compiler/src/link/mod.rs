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
//! Scope: Linux x86-64 only. PE/COFF, shared libraries and lazy binding are M22
//! follow-up work and fail closed with `E4020` or a stable `tess-link: error:`
//! message instead of falling back to a system tool.

pub mod elf;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::obj::archive::{read_archive, ArchiveMember};
use crate::obj::{ObjectFile, ObjectFormat, RelocKind, SectionKind};

/// Linker invocation options.
#[derive(Debug, Clone, Default)]
pub struct LinkOptions {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    pub target: String,
    pub entry: Option<String>,
    pub print_map: bool,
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
    libc_name_offset: u32,
}

const DYNAMIC_ENTRIES: u64 = 14;

const PAGE: u64 = 0x1000;
const BASE_ADDRESS: u64 = 0x400000;
const HOST_TARGET: &str = "x86_64-unknown-linux-gnu";

/// Linux interpreter used by dynamically linked executables.
const INTERP_PATH: &[u8] = b"/lib64/ld-linux-x86-64.so.2\0";
/// Dynamic library the runtime imports from.
const LIBC_SONAME: &str = "libc.so.6";
/// `R_X86_64_JUMP_SLOT` (`.rela.plt`).
const R_X86_64_JUMP_SLOT: u64 = 7;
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
const DT_BIND_NOW: u64 = 24;
const DT_PLTREL: u64 = 20;
const DT_JMPREL: u64 = 23;
const DT_FLAGS: u64 = 30;
const DT_FLAGS_1: u64 = 0x6fff_fffb;
const DF_BIND_NOW: u64 = 0x8;
const DF_1_NOW: u64 = 0x1;
const DT_RELA: u64 = 7;
/// SysV hash bucket count (a conventional prime keeps lookups short).
const HASH_BUCKETS: u64 = 101;

/// libc symbols the Tess runtime may import. Undefined symbols outside this set
/// still fail the link (fail closed).
const LIBC_IMPORTS: &[&str] = &["dlclose", "dlerror", "dlopen", "dlsym", "longjmp"];

fn is_libc_import(name: &str) -> bool {
    LIBC_IMPORTS.contains(&name)
}

/// Link the configured inputs into a static ELF64 executable.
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

    let mut defined: BTreeMap<String, SymbolLocation> = BTreeMap::new();
    for index in 0..loaded.len() {
        define_object_symbols(
            &loaded[index].origin,
            index,
            &loaded[index].object,
            &mut defined,
        )?;
    }

    let entry = options
        .entry
        .clone()
        .unwrap_or_else(|| "_start".to_string());

    // Pull archive members until every needed symbol is defined.
    loop {
        let needed = collect_needed(&entry, &loaded);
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

    let needed = collect_needed(&entry, &loaded);
    let missing: Vec<String> = needed
        .into_iter()
        .filter(|name| !defined.contains_key(name))
        .collect();
    let mut dynamic_imports: Vec<String> = Vec::new();
    let mut hard_missing: Vec<String> = Vec::new();
    for name in missing {
        if is_libc_import(&name) {
            dynamic_imports.push(name);
        } else {
            hard_missing.push(name);
        }
    }
    if !hard_missing.is_empty() {
        return Err(format!("undefined symbol: {}", hard_missing.join(", ")));
    }
    let dynamic = !dynamic_imports.is_empty();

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

    // Reserve M22B dynamic tables (PLT, .interp, .dynstr/.dynsym/.rela.plt/
    // .hash/.dynamic, .got.plt) before layout. Address-dependent fields are
    // filled once segment addresses are known.
    let dynamic_tables = if dynamic {
        Some(prepare_dynamic_tables(&mut outputs, &dynamic_imports))
    } else {
        None
    };

    // Lay out segments: header, then page-aligned RX / R / RW segments.
    let text_size = outputs[0].data.len() as u64;
    let rodata_size = outputs[1].data.len() as u64;
    let data_size = outputs[2].data.len() as u64;
    let load_count = (!outputs[0].data.is_empty()) as u64
        + (!outputs[1].data.is_empty()) as u64
        + (!outputs[2].data.is_empty()) as u64;
    let phnum = load_count + 1 + (dynamic_tables.is_some() as u64) * 3; // header PT_LOAD + PT_INTERP + PT_DYNAMIC + PT_GNU_STACK
    let mut cursor = align_up(64 + phnum * 56, PAGE);
    if text_size > 0 {
        outputs[0].offset = cursor;
        outputs[0].vaddr = BASE_ADDRESS + cursor;
        cursor = align_up(cursor + text_size, PAGE);
    }
    if rodata_size > 0 {
        outputs[1].offset = cursor;
        outputs[1].vaddr = BASE_ADDRESS + cursor;
        cursor = align_up(cursor + rodata_size, PAGE);
    }
    if data_size > 0 {
        outputs[2].offset = cursor;
        outputs[2].vaddr = BASE_ADDRESS + cursor;
    }

    // Fill the dynamic tables and PLT stubs now that addresses are known.
    let plt_addresses = match &dynamic_tables {
        Some(tables) => finalize_dynamic_tables(&mut outputs, tables)?,
        None => BTreeMap::new(),
    };

    // Resolve symbol addresses and apply relocations.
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
                    RelocKind::Abs64 => address.wrapping_add(reloc.addend as u64),
                    RelocKind::Abs32 | RelocKind::Abs32Nb => {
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
                let patch_offset = base_offset
                    .checked_add(reloc.offset)
                    .ok_or_else(|| "debug relocation offset overflow".to_string())?;
                let value = match reloc.kind {
                    RelocKind::Abs64 => address.wrapping_add(reloc.addend as u64),
                    RelocKind::Pc32 | RelocKind::Plt32 => {
                        // File-only sections have no virtual address; use the
                        // section-relative field offset as the encoding
                        // origin, matching a reader that treats the section
                        // address as zero (`.eh_frame` FDEs only).
                        let displacement = address as i64 + reloc.addend - patch_offset as i64;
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

    let entry_address = defined
        .get(&entry)
        .and_then(|location| {
            let (output_index, offset) = placements[location.object][location.section]?;
            Some(outputs[output_index].vaddr + offset + location.value)
        })
        .ok_or_else(|| format!("undefined entry symbol `{entry}`"))?;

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
    let image = match &dynamic_tables {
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
                filesz: 16 * DYNAMIC_ENTRIES,
            },
            &file_sections,
        )?,
        None => elf::write_executable_with_sections(entry_address, &segments, &file_sections)?,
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
        entry,
        entry_address,
        text_size,
        rodata_size,
        data_size,
        symbols,
        dynamic_imports,
    })
}

/// Reserve the dynamic table regions inside the output sections.
fn prepare_dynamic_tables(outputs: &mut [OutputSection], imports: &[String]) -> DynamicTables {
    let count = imports.len() as u64;

    let text = &mut outputs[0];
    let plt_offset = align_up(text.data.len() as u64, 16);
    text.data.resize((plt_offset + count * 16) as usize, 0);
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
    let libc_name_offset = dynstr.len() as u32;
    dynstr.extend_from_slice(LIBC_SONAME.as_bytes());
    dynstr.push(0);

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
        .resize((dynamic_offset + 16 * DYNAMIC_ENTRIES) as usize, 0);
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
        libc_name_offset,
    }
}

/// Fill the dynamic tables and PLT/GOT once segment addresses are known.
fn finalize_dynamic_tables(
    outputs: &mut [OutputSection],
    tables: &DynamicTables,
) -> Result<BTreeMap<String, u64>, String> {
    let imports = &tables.imports;
    let count = imports.len() as u64;
    let plt_base = outputs[0].vaddr + tables.plt_offset;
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

    // `.dynamic`: names libc, points at the tables, and requests eager binding.
    let entries: [(u64, u64); DYNAMIC_ENTRIES as usize] = [
        (DT_NEEDED, tables.libc_name_offset as u64),
        (DT_HASH, hash_vaddr),
        (DT_STRTAB, dynstr_vaddr),
        (DT_SYMTAB, dynsym_vaddr),
        (DT_STRSZ, tables.dynstr_len),
        (DT_SYMENT, 24),
        (DT_PLTGOT, got_base),
        (DT_JMPREL, rela_vaddr),
        (DT_PLTRELSZ, 24 * count),
        (DT_PLTREL, DT_RELA),
        (DT_FLAGS, DF_BIND_NOW),
        (DT_BIND_NOW, 0),
        (DT_FLAGS_1, DF_1_NOW),
        (DT_NULL, 0),
    ];
    let mut dynamic = vec![0u8; (16 * DYNAMIC_ENTRIES) as usize];
    for (index, (tag, value)) in entries.iter().enumerate() {
        put_u64(&mut dynamic, 16 * index, *tag);
        put_u64(&mut dynamic, 16 * index + 8, *value);
    }
    write_at(&mut outputs[1].data, tables.dynamic_offset, &dynamic)?;

    // PLT stubs jump through their GOT slot (`ff 25 disp32`), which the loader
    // overwrites under DF_BIND_NOW before transferring control to `_start`.
    let mut plt_addresses = BTreeMap::new();
    for (index, name) in imports.iter().enumerate() {
        let plt_address = plt_base + 16 * index as u64;
        let got_address = got_base + 8 * (GOT_RESERVED + index as u64);
        let displacement = got_address as i64 - (plt_address + 6) as i64;
        let narrow = i32::try_from(displacement)
            .map_err(|_| format!("PLT displacement for `{name}` does not fit in 32 bits"))?;
        let at = (tables.plt_offset + 16 * index as u64) as usize;
        let mut stub = [0x90u8; 16];
        stub[0] = 0xff;
        stub[1] = 0x25;
        stub[2..6].copy_from_slice(&narrow.to_le_bytes());
        write_at(&mut outputs[0].data, at as u64, &stub)?;

        let mut slot = [0u8; 8];
        slot.copy_from_slice(&(plt_address + 6).to_le_bytes());
        let got_at = tables.got_offset + 8 * (GOT_RESERVED + index as u64);
        write_at(&mut outputs[2].data, got_at, &slot)?;

        plt_addresses.insert(name.clone(), plt_address);
    }

    Ok(plt_addresses)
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

fn put_u32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut [u8], at: usize, value: u64) {
    out[at..at + 8].copy_from_slice(&value.to_le_bytes());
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
    if !cfg!(all(target_arch = "x86_64", target_os = "linux")) || target != HOST_TARGET {
        return Err(format!(
            "E4020: `tess-link` currently supports the `x86_64-unknown-linux-gnu` ELF target (static and libc dynamic imports) on a Linux x86-64 host only (requested `{target}`); PE/COFF, shared libraries and cross targets are M22 follow-up work"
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

fn collect_needed(entry: &str, loaded: &[LoadedObject]) -> BTreeSet<String> {
    let mut needed = BTreeSet::new();
    needed.insert(entry.to_string());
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
        SectionKind::Debug | SectionKind::EhFrame | SectionKind::NoteGnuStack => None,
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
