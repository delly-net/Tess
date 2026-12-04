//! Self-hosted static ELF64 linker (v0.5 M22A).
//!
//! `tess-link` consumes ELF64 `ET_REL` objects and GNU `ar` archives, resolves
//! global symbols (pulling archive members on demand), applies the relocation
//! kinds emitted by the M20 assembler and writes a static `ET_EXEC` image. No
//! system linker, `cc` or `ld` is invoked.
//!
//! Scope: Linux x86-64 only. PE/COFF, dynamic imports and shared libraries are
//! M22 follow-up work and fail closed with `E4020` instead of falling back to a
//! system tool.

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

const PAGE: u64 = 0x1000;
const BASE_ADDRESS: u64 = 0x400000;
const HOST_TARGET: &str = "x86_64-unknown-linux-gnu";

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
    if !missing.is_empty() {
        return Err(format!("undefined symbol: {}", missing.join(", ")));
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

    // Lay out segments: header, then page-aligned RX / R / RW segments.
    let text_size = outputs[0].data.len() as u64;
    let rodata_size = outputs[1].data.len() as u64;
    let data_size = outputs[2].data.len() as u64;
    let load_count = (!outputs[0].data.is_empty()) as u64
        + (!outputs[1].data.is_empty()) as u64
        + (!outputs[2].data.is_empty()) as u64;
    let phnum = load_count + 1; // PT_GNU_STACK always present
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
                        "undefined symbol `{}` referenced by {}",
                        reloc.symbol, loaded_object.origin
                    )
                })?;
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

    let image = elf::write_executable(entry_address, &segments)?;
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
    })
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
            "E4020: `tess-link` currently supports the static `x86_64-unknown-linux-gnu` ELF target on a Linux x86-64 host only (requested `{target}`); PE/COFF and cross targets are M22 follow-up work"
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
        SectionKind::Debug | SectionKind::NoteGnuStack => None,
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
