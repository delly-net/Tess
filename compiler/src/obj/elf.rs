//! ELF64 relocatable writer and reader (v0.5 M20).
//!
//! The writer emits a standard `ET_REL` object usable by GNU `ld`/`cc`:
//! `.text`, `.rodata`, `.data`, `.bss`, optional `.pdata`/`.xdata`,
//! `.note.GNU-stack`, one `.rela.<name>` section per section that needs
//! relocations, plus `.symtab`, `.strtab` and `.shstrtab`.
//!
//! Layout and symbol order are deterministic: sections follow
//! [`SectionKind::order`], symbols are locals-by-name then globals-by-name, and
//! no timestamp, host name or absolute path is written.

use super::{
    cstr_at, read_u16, read_u32, read_u64, write_u16, write_u32, write_u64, ObjectFile,
    ObjectFormat, RelocKind, Relocation, Section, SectionKind, Symbol,
};

const SHT_NULL: u32 = 0;
const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_RELA: u32 = 4;
const SHT_DYNAMIC: u32 = 6;
const SHT_NOBITS: u32 = 8;
const SHT_DYNSYM: u32 = 11;

const SHF_WRITE: u64 = 0x1;
const SHF_ALLOC: u64 = 0x2;
const SHF_EXECINSTR: u64 = 0x4;

const STB_LOCAL: u8 = 0;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const STT_NOTYPE: u8 = 0;
const STT_FUNC: u8 = 2;

const SHN_UNDEF: u16 = 0;
const DT_NEEDED: i64 = 1;

const R_X86_64_64: u32 = 1;
const R_X86_64_PC32: u32 = 2;
const R_X86_64_PLT32: u32 = 4;
const R_X86_64_32: u32 = 10;
const R_X86_64_32S: u32 = 11;

const EM_X86_64: u16 = 62;
const ET_REL: u16 = 1;
const ET_DYN: u16 = 3;

#[derive(Debug, Default)]
struct OutSection {
    name: String,
    sh_type: u32,
    flags: u64,
    align: u64,
    entsize: u64,
    data: Vec<u8>,
    size: u64,
    link: u32,
    info: u32,
    offset: u64,
}

fn section_flags(kind: SectionKind) -> u64 {
    match kind {
        SectionKind::Text => SHF_ALLOC | SHF_EXECINSTR,
        SectionKind::Data | SectionKind::Bss => SHF_ALLOC | SHF_WRITE,
        SectionKind::Rodata
        | SectionKind::Pdata
        | SectionKind::Xdata
        | SectionKind::EhFrame
        | SectionKind::Resource => SHF_ALLOC,
        SectionKind::NoteGnuStack | SectionKind::Debug => 0,
    }
}

fn section_type(kind: SectionKind) -> u32 {
    match kind {
        SectionKind::Bss => SHT_NOBITS,
        _ => SHT_PROGBITS,
    }
}

fn elf_reloc_type(kind: RelocKind) -> u32 {
    match kind {
        RelocKind::Pc32 => R_X86_64_PC32,
        RelocKind::Plt32 => R_X86_64_PLT32,
        RelocKind::Abs64 => R_X86_64_64,
        RelocKind::Abs32 | RelocKind::Abs32Nb => R_X86_64_32,
        RelocKind::SecRel => R_X86_64_32S,
    }
}

fn reloc_kind_from_elf(value: u32) -> RelocKind {
    match value {
        R_X86_64_64 => RelocKind::Abs64,
        R_X86_64_PC32 => RelocKind::Pc32,
        R_X86_64_PLT32 => RelocKind::Plt32,
        R_X86_64_32 => RelocKind::Abs32,
        // `R_X86_64_32S` is used for section-relative debug references
        // (`.debug_info` -> `.debug_loc`, v0.5 M22W).
        R_X86_64_32S => RelocKind::SecRel,
        _ => RelocKind::Abs32,
    }
}

/// Encode an [`ObjectFile`] as ELF64 `ET_REL`.
pub fn write(object: &ObjectFile) -> Result<Vec<u8>, String> {
    let content_order = object.ordered_sections();

    // Content sections, in canonical order.
    let mut out: Vec<OutSection> = Vec::new();
    out.push(OutSection {
        name: String::new(),
        sh_type: SHT_NULL,
        ..OutSection::default()
    });
    // object section index -> ELF section header index
    let mut header_index = vec![0u32; object.sections.len()];
    for index in &content_order {
        let section = &object.sections[*index];
        let header = out.len() as u32;
        header_index[*index] = header;
        out.push(OutSection {
            name: section.name.clone(),
            sh_type: section_type(section.kind),
            flags: section_flags(section.kind),
            align: section.align.max(1),
            entsize: 0,
            data: section.data.clone(),
            size: section.data.len() as u64,
            ..OutSection::default()
        });
    }

    // Symbol table.
    let symbol_order = object.ordered_symbols();
    let mut symbol_index = std::collections::BTreeMap::new();
    // Offset 0 is the empty string used by the null symbol.
    let mut strtab: Vec<u8> = vec![0];
    // index 0 is the null symbol, then locals, then globals.
    symbol_index.insert(String::new(), 0u32);
    for (position, index) in symbol_order.iter().enumerate() {
        let symbol = &object.symbols[*index];
        symbol_index.insert(symbol.name.clone(), position as u32 + 1);
        strtab.extend_from_slice(symbol.name.as_bytes());
        strtab.push(0);
    }
    strtab.push(0);

    // Relocation sections.
    let mut rela: Vec<(String, u32, u64, Vec<u8>)> = Vec::new();
    for index in &content_order {
        let section = &object.sections[*index];
        if section.relocs.is_empty() {
            continue;
        }
        let mut data = Vec::new();
        for reloc in &section.relocs {
            let symbol = symbol_index.get(&reloc.symbol).ok_or_else(|| {
                format!(
                    "internal: relocation references unknown symbol `{}` in {}",
                    reloc.symbol, section.name
                )
            })?;
            write_u64(&mut data, reloc.offset);
            let info = ((*symbol as u64) << 32) | elf_reloc_type(reloc.kind) as u64;
            write_u64(&mut data, info);
            write_u64(&mut data, reloc.addend as u64);
        }
        let name = if section.name == ".text" {
            ".rela.text".to_string()
        } else if section.name == ".data" {
            ".rela.data".to_string()
        } else {
            format!(".rela{}", section.name)
        };
        rela.push((
            name,
            u32::from(header_index[*index]),
            section.align.max(1),
            data,
        ));
    }

    let symtab_header = out.len() as u32 + rela.len() as u32;
    let strtab_header = symtab_header + 1;
    let shstrtab_header = strtab_header + 1;

    for (name, info, align, data) in rela {
        out.push(OutSection {
            name,
            sh_type: SHT_RELA,
            flags: 0,
            align,
            entsize: 24,
            size: data.len() as u64,
            data,
            link: symtab_header,
            info,
            offset: 0,
        });
    }
    // sh_info is the target section index; sh_link is the symbol table.
    let _ = symtab_header;

    // Symbol table data.
    let mut symtab = Vec::new();
    // null symbol
    write_u32(&mut symtab, 0);
    symtab.push(0);
    symtab.push(0);
    write_u16(&mut symtab, 0);
    write_u64(&mut symtab, 0);
    write_u64(&mut symtab, 0);
    let mut name_offset = 1u32; // index 0 is the empty string
    for index in &symbol_order {
        let symbol = &object.symbols[*index];
        let local = if symbol.global { STB_GLOBAL } else { STB_LOCAL };
        let kind = if symbol.function {
            STT_FUNC
        } else {
            STT_NOTYPE
        };
        let (shndx, value) = match symbol.section {
            Some(section) => (header_index[section] as u16, symbol.value),
            None => (0u16, 0u64),
        };
        write_u32(&mut symtab, name_offset);
        name_offset += symbol.name.len() as u32 + 1;
        symtab.push((local << 4) | kind);
        symtab.push(0);
        write_u16(&mut symtab, shndx);
        write_u64(&mut symtab, value);
        write_u64(&mut symtab, symbol.size);
    }

    out.push(OutSection {
        name: ".symtab".to_string(),
        sh_type: SHT_SYMTAB,
        flags: 0,
        align: 8,
        entsize: 24,
        size: symtab.len() as u64,
        data: symtab,
        link: strtab_header,
        info: (1 + object
            .symbols
            .iter()
            .filter(|symbol| !symbol.global)
            .count()) as u32,
        offset: 0,
    });
    out.push(OutSection {
        name: ".strtab".to_string(),
        sh_type: SHT_STRTAB,
        flags: 0,
        align: 1,
        entsize: 0,
        size: strtab.len() as u64,
        data: strtab,
        ..OutSection::default()
    });

    // Section name table.
    let mut shstrtab = vec![0u8];
    let mut shname = Vec::new();
    for section in &out {
        let offset = shstrtab.len() as u32;
        shname.push(offset);
        shstrtab.extend_from_slice(section.name.as_bytes());
        shstrtab.push(0);
    }
    let shstr_offset = shstrtab.len() as u32;
    shstrtab.extend_from_slice(b".shstrtab\0");
    out.push(OutSection {
        name: ".shstrtab".to_string(),
        sh_type: SHT_STRTAB,
        flags: 0,
        align: 1,
        size: shstrtab.len() as u64,
        data: shstrtab,
        ..OutSection::default()
    });
    shname.push(shstr_offset);

    // Lay out file offsets.
    let mut offset = 64usize;
    for section in &mut out {
        let align = section.align.max(1) as usize;
        offset = align_up(offset, align);
        section.offset = offset as u64;
        if section.sh_type != SHT_NOBITS {
            offset += section.data.len();
        }
    }
    let section_table_offset = align_up(offset, 8);

    // Header.
    let mut file = Vec::with_capacity(section_table_offset + out.len() * 64);
    file.extend_from_slice(&[0x7f, b'E', b'L', b'F']);
    file.push(2); // ELFCLASS64
    file.push(1); // little endian
    file.push(1); // version
    file.push(0); // SysV ABI
    file.push(0); // ABI version
    file.extend_from_slice(&[0u8; 7]);
    write_u16(&mut file, ET_REL);
    write_u16(&mut file, EM_X86_64);
    write_u32(&mut file, 1); // e_version
    write_u64(&mut file, 0); // e_entry
    write_u64(&mut file, 0); // e_phoff
    write_u64(&mut file, section_table_offset as u64);
    write_u32(&mut file, 0); // e_flags
    write_u16(&mut file, 64); // e_ehsize
    write_u16(&mut file, 0); // e_phentsize
    write_u16(&mut file, 0); // e_phnum
    write_u16(&mut file, 64); // e_shentsize
    write_u16(&mut file, out.len() as u16);
    write_u16(&mut file, shstrtab_header as u16);

    for section in &out {
        if section.sh_type != SHT_NOBITS {
            file.resize(section.offset as usize, 0);
            file.extend_from_slice(&section.data);
        }
    }
    file.resize(section_table_offset, 0);
    for (index, section) in out.iter().enumerate() {
        write_u32(&mut file, shname[index]);
        write_u32(&mut file, section.sh_type);
        write_u64(&mut file, section.flags);
        write_u64(&mut file, 0); // addr
        write_u64(&mut file, section.offset);
        write_u64(&mut file, section.size);
        write_u32(&mut file, section.link);
        write_u32(&mut file, section.info);
        write_u64(&mut file, section.align.max(1));
        write_u64(&mut file, section.entsize);
    }

    Ok(file)
}

fn align_up(value: usize, align: usize) -> usize {
    if align <= 1 {
        value
    } else {
        (value + align - 1) & !(align - 1)
    }
}

/// Parse an ELF64 relocatable object back into the shared model.
pub fn read(bytes: &[u8]) -> Result<ObjectFile, String> {
    if bytes.len() < 64 {
        return Err("truncated ELF header".to_string());
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err("unsupported ELF class or endianness".to_string());
    }
    let machine = read_u16(bytes, 18)?;
    if machine != EM_X86_64 {
        return Err(format!("unsupported ELF machine 0x{machine:04x}"));
    }
    let section_offset = read_u64(bytes, 40)? as usize;
    let section_size = read_u16(bytes, 58)? as usize;
    let section_count = read_u16(bytes, 60)? as usize;
    let shstr_index = read_u16(bytes, 62)? as usize;

    let mut raw_sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = section_offset + index * section_size;
        raw_sections.push(RawSection {
            name_offset: read_u32(bytes, base)?,
            sh_type: read_u32(bytes, base + 4)?,
            flags: read_u64(bytes, base + 8)?,
            offset: read_u64(bytes, base + 24)? as usize,
            size: read_u64(bytes, base + 32)? as usize,
            link: read_u32(bytes, base + 40)? as usize,
            info: read_u32(bytes, base + 44)? as usize,
            align: read_u64(bytes, base + 48)?,
        });
    }
    let shstr_header = raw_sections
        .get(shstr_index)
        .ok_or_else(|| "missing section name table".to_string())?;
    let shstr = bytes
        .get(shstr_header.offset..shstr_header.offset + shstr_header.size)
        .ok_or_else(|| "truncated section name table".to_string())?;
    let names: Vec<String> = raw_sections
        .iter()
        .map(|section| cstr_at(shstr, section.name_offset as usize))
        .collect();

    // Symbol table and its string table.
    let mut symbols: Vec<Symbol> = Vec::new();
    let mut sym_names: Vec<String> = Vec::new();
    if let Some((sym_index, sym_section)) = raw_sections
        .iter()
        .enumerate()
        .find(|(_, section)| section.sh_type == SHT_SYMTAB)
    {
        let strtab = raw_sections
            .get(sym_section.link)
            .and_then(|section| bytes.get(section.offset..section.offset + section.size))
            .ok_or_else(|| "missing symbol string table".to_string())?;
        let count = sym_section.size / 24;
        for index in 0..count {
            let base = sym_section.offset + index * 24;
            let name_offset = read_u32(bytes, base)? as usize;
            let info = bytes
                .get(base + 4)
                .ok_or_else(|| "truncated symbol".to_string())?
                .to_owned();
            let shndx = read_u16(bytes, base + 6)?;
            let value = read_u64(bytes, base + 8)?;
            let size = read_u64(bytes, base + 16)?;
            let name = cstr_at(strtab, name_offset);
            let kind = info & 0xf;
            let is_section = kind == 3;
            sym_names.push(name.clone());
            if index == 0 {
                symbols.push(Symbol::undefined(String::new()));
                continue;
            }
            if is_section {
                // Placeholder; relocations through section symbols are mapped
                // to the section name below.
                symbols.push(Symbol::undefined(String::new()));
                continue;
            }
            symbols.push(Symbol {
                name,
                section: if shndx == 0 {
                    None
                } else {
                    Some(shndx as usize - 1)
                },
                value,
                size,
                global: (info >> 4) == STB_GLOBAL,
                function: kind == STT_FUNC,
                prologue_size: 0,
                stack_size: 0,
            });
        }
        let _ = sym_index;
    }

    // Map ELF section header index -> object section index.
    let mut header_to_object = vec![None; raw_sections.len()];
    let mut object = ObjectFile::new(ObjectFormat::Elf64);
    for (index, section) in raw_sections.iter().enumerate() {
        if index == 0 || matches!(section.sh_type, SHT_SYMTAB | SHT_STRTAB | SHT_RELA) {
            continue;
        }
        let kind = kind_from_name(&names[index]);
        let align = section.align.max(1);
        let data = if section.sh_type == SHT_NOBITS {
            vec![0u8; section.size]
        } else {
            bytes
                .get(section.offset..section.offset + section.size)
                .ok_or_else(|| format!("truncated section {}", names[index]))?
                .to_vec()
        };
        let position = object.sections.len();
        object.sections.push(Section {
            name: names[index].clone(),
            kind,
            align,
            data,
            relocs: Vec::new(),
        });
        header_to_object[index] = Some(position);
    }

    // Relocations.
    for (index, section) in raw_sections.iter().enumerate() {
        if section.sh_type != SHT_RELA {
            continue;
        }
        let Some(target) = header_to_object.get(section.info).copied().flatten() else {
            continue;
        };
        let count = section.size / 24;
        for entry in 0..count {
            let base = section.offset + entry * 24;
            let offset = read_u64(bytes, base)?;
            let info = read_u64(bytes, base + 8)?;
            let addend = read_u64(bytes, base + 16)? as i64;
            let symbol_index = (info >> 32) as usize;
            let kind = reloc_kind_from_elf((info & 0xffff_ffff) as u32);
            let symbol = sym_names.get(symbol_index).cloned().unwrap_or_default();
            object.sections[target].relocs.push(Relocation {
                offset,
                symbol,
                kind,
                addend,
            });
        }
        let _ = index;
    }

    // Keep only meaningful symbols in the shared model and remap their
    // section numbers from ELF header indices to object section indices.
    let mut symbol_list: Vec<Symbol> = symbols
        .into_iter()
        .zip(sym_names)
        .filter_map(|(symbol, name)| {
            if symbol.name.is_empty() && !name.is_empty() {
                let mut symbol = symbol;
                symbol.name = name;
                Some(symbol)
            } else if symbol.name.is_empty() {
                None
            } else {
                Some(symbol)
            }
        })
        .collect();
    for symbol in &mut symbol_list {
        if let Some(section) = symbol.section {
            symbol.section = header_to_object.get(section + 1).copied().flatten();
        }
    }
    object.symbols = symbol_list;
    Ok(object)
}

/// A symbol exported by a dynamic ELF image (`.dynsym`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicExport {
    pub name: String,
    pub value: u64,
    pub size: u64,
    pub binding: u8,
    pub kind: u8,
}

/// One section of a dynamic ELF image, with its file contents.
#[derive(Debug, Clone)]
pub struct DynamicSection {
    pub name: String,
    pub sh_type: u32,
    pub addr: u64,
    pub data: Vec<u8>,
}

/// Read-only view of an ELF64 `ET_DYN` shared object (v0.5 M22I).
#[derive(Debug, Clone)]
pub struct DynamicImage {
    /// `DT_NEEDED` library names, deduplicated and sorted.
    pub needed: Vec<String>,
    /// Sections in section-table order.
    pub sections: Vec<DynamicSection>,
    /// Defined global/weak symbols from `.dynsym`, sorted by name.
    pub exports: Vec<DynamicExport>,
}

impl DynamicImage {
    /// Look up a section by name.
    pub fn section(&self, name: &str) -> Option<&DynamicSection> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// Look up an exported symbol by name.
    pub fn export(&self, name: &str) -> Option<&DynamicExport> {
        self.exports.iter().find(|export| export.name == name)
    }
}

/// Read an ELF64 `ET_DYN` shared object's sections, dynamic exports and
/// `DT_NEEDED` entries without executing it or calling a C compiler.
///
/// Only Linux x86-64 images with a section header table are accepted; the
/// `M22I` `abi verify` path relies on `.dynsym`/`.dynstr` and the embedded ABI
/// manifest in `.rodata`. Errors are user-facing (stable `abi verify:` prefix).
pub fn read_dynamic(bytes: &[u8]) -> Result<DynamicImage, String> {
    if bytes.len() < 4 {
        return Err("truncated ELF header".to_string());
    }
    if &bytes[0..4] != b"\x7fELF" {
        return Err("not an ELF file".to_string());
    }
    if bytes.len() < 64 {
        return Err("truncated ELF header".to_string());
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err("unsupported ELF class or endianness".to_string());
    }
    let machine = read_u16(bytes, 18)?;
    if machine != EM_X86_64 {
        return Err(format!("unsupported ELF machine 0x{machine:04x}"));
    }
    let e_type = read_u16(bytes, 16)?;
    if e_type != ET_DYN {
        return Err(format!(
            "expected an ELF shared object (ET_DYN), found ELF type {e_type}"
        ));
    }
    let section_offset = read_u64(bytes, 40)? as usize;
    let section_size = read_u16(bytes, 58)? as usize;
    let section_count = read_u16(bytes, 60)? as usize;
    let shstr_index = read_u16(bytes, 62)? as usize;
    if section_offset == 0 || section_count == 0 {
        return Err("ELF shared object has no section header table".to_string());
    }
    if section_size < 64 {
        return Err("invalid ELF section header size".to_string());
    }
    let table_end = section_offset
        .checked_add(
            section_count
                .checked_mul(section_size)
                .ok_or_else(|| "ELF section table overflow".to_string())?,
        )
        .ok_or_else(|| "ELF section table overflow".to_string())?;
    if table_end > bytes.len() {
        return Err("truncated ELF section header table".to_string());
    }

    let mut raw = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = section_offset + index * section_size;
        raw.push(RawSection {
            name_offset: read_u32(bytes, base)?,
            sh_type: read_u32(bytes, base + 4)?,
            flags: read_u64(bytes, base + 8)?,
            offset: read_u64(bytes, base + 24)? as usize,
            size: read_u64(bytes, base + 32)? as usize,
            link: read_u32(bytes, base + 40)? as usize,
            info: read_u32(bytes, base + 44)? as usize,
            align: read_u64(bytes, base + 48)?,
        });
    }
    let shstr_header = raw
        .get(shstr_index)
        .ok_or_else(|| "missing section name table".to_string())?;
    let shstr = bytes
        .get(shstr_header.offset..shstr_header.offset + shstr_header.size)
        .ok_or_else(|| "truncated section name table".to_string())?;

    let mut sections = Vec::with_capacity(section_count.saturating_sub(1));
    for (index, section) in raw.iter().enumerate() {
        if index == 0 {
            continue;
        }
        let name = if (section.name_offset as usize) < shstr.len() {
            cstr_at(shstr, section.name_offset as usize)
        } else {
            String::new()
        };
        let data = if section.sh_type == SHT_NOBITS {
            Vec::new()
        } else {
            bytes
                .get(section.offset..section.offset + section.size)
                .ok_or_else(|| format!("truncated section `{name}`"))?
                .to_vec()
        };
        sections.push(DynamicSection {
            name,
            sh_type: section.sh_type,
            addr: 0,
            data,
        });
    }
    // Preserve `sh_addr` for consumers that resolve virtual addresses.
    for (index, _section) in raw.iter().enumerate().skip(1) {
        sections[index - 1].addr = read_u64(bytes, section_offset + index * section_size + 16)?;
    }

    let dynsym_index = raw
        .iter()
        .position(|section| section.sh_type == SHT_DYNSYM)
        .ok_or_else(|| "ELF shared object has no .dynsym table".to_string())?;
    let dynsym = &raw[dynsym_index];
    let dynstr = raw
        .get(dynsym.link)
        .and_then(|section| bytes.get(section.offset..section.offset + section.size))
        .ok_or_else(|| "missing dynamic symbol string table".to_string())?;

    let mut exports = Vec::new();
    let entry_count = dynsym.size / 24;
    for index in 0..entry_count {
        let base = dynsym.offset + index * 24;
        if base + 24 > bytes.len() {
            return Err("truncated dynamic symbol table".to_string());
        }
        let name_offset = read_u32(bytes, base)? as usize;
        let info = bytes[base + 4];
        let shndx = read_u16(bytes, base + 6)?;
        let binding = info >> 4;
        let kind = info & 0xf;
        if index == 0 || shndx == SHN_UNDEF || name_offset >= dynstr.len() {
            continue;
        }
        if !matches!(binding, STB_GLOBAL | STB_WEAK) {
            continue;
        }
        let name = cstr_at(dynstr, name_offset);
        if name.is_empty() {
            continue;
        }
        exports.push(DynamicExport {
            name,
            value: read_u64(bytes, base + 8)?,
            size: read_u64(bytes, base + 16)?,
            binding,
            kind,
        });
    }
    exports.sort_by(|left, right| left.name.cmp(&right.name));

    let mut needed = Vec::new();
    if let Some(dynamic) = raw.iter().find(|section| section.sh_type == SHT_DYNAMIC) {
        let dynamic_data = bytes
            .get(dynamic.offset..dynamic.offset + dynamic.size)
            .ok_or_else(|| "truncated dynamic section".to_string())?;
        for entry in dynamic_data.chunks_exact(16) {
            let tag = i64::from_le_bytes(entry[0..8].try_into().unwrap());
            if tag != DT_NEEDED {
                continue;
            }
            let offset = u64::from_le_bytes(entry[8..16].try_into().unwrap()) as usize;
            if offset < dynstr.len() {
                let name = cstr_at(dynstr, offset);
                if !name.is_empty() {
                    needed.push(name);
                }
            }
        }
    }
    needed.sort();
    needed.dedup();

    Ok(DynamicImage {
        needed,
        sections,
        exports,
    })
}

#[derive(Debug)]
#[allow(dead_code)]
struct RawSection {
    name_offset: u32,
    sh_type: u32,
    flags: u64,
    offset: usize,
    size: usize,
    link: usize,
    info: usize,
    align: u64,
}

fn kind_from_name(name: &str) -> SectionKind {
    match name {
        ".text" => SectionKind::Text,
        ".rodata" => SectionKind::Rodata,
        ".data" => SectionKind::Data,
        ".bss" => SectionKind::Bss,
        ".pdata" => SectionKind::Pdata,
        ".xdata" => SectionKind::Xdata,
        ".eh_frame" => SectionKind::EhFrame,
        ".note.GNU-stack" => SectionKind::NoteGnuStack,
        ".rsrc" => SectionKind::Resource,
        _ => SectionKind::Debug,
    }
}
