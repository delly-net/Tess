//! COFF x64 writer and reader (v0.5 M20).
//!
//! Produces a standard 18-byte-symbol COFF object (`Machine=0x8664`) with
//! `.text`, `.data`, `.rdata`, `.bss`, `.pdata` and `.xdata` sections. For each
//! function symbol the writer synthesises a `RUNTIME_FUNCTION` entry and a
//! minimal `UNWIND_INFO` record describing `push rbp` / `mov rbp, rsp` /
//! `sub rsp, N`.
//!
//! This environment is Linux, so COFF output is covered by structural and
//! round-trip tests only; PE linking/running is intentionally not claimed.

use std::collections::BTreeMap;

use super::{
    cstr_at, read_u16, read_u32, write_u16, write_u32, ObjectFile, ObjectFormat, RelocKind,
    Relocation, Section, SectionKind, Symbol, COFF_MACHINE_X64,
};

const SCN_CODE: u32 = 0x0000_0020;
const SCN_INITIALIZED_DATA: u32 = 0x0000_0040;
const SCN_UNINITIALIZED_DATA: u32 = 0x0000_0080;
const SCN_EXECUTE: u32 = 0x2000_0000;
const SCN_READ: u32 = 0x4000_0000;
const SCN_WRITE: u32 = 0x8000_0000;

const REL_ADDR64: u16 = 0x0001;
const REL_ADDR32: u16 = 0x0002;
const REL_ADDR32NB: u16 = 0x0003;
const REL_REL32: u16 = 0x0004;
const REL_SECREL: u16 = 0x0005;

const IMAGE_SCN_ALIGN_1: u32 = 0x0010_0000;
/// Section header flag: NumberOfRelocations == 0xFFFF is an overflow marker;
/// the real count lives in the first relocation entry's VirtualAddress field.
const IMAGE_SCN_LNK_NRELOC_OVFL: u32 = 0x0100_0000;

fn characteristics(kind: SectionKind, align: u64) -> u32 {
    let base = match kind {
        SectionKind::Text => SCN_CODE | SCN_EXECUTE | SCN_READ,
        SectionKind::Data => SCN_INITIALIZED_DATA | SCN_READ | SCN_WRITE,
        SectionKind::Rodata | SectionKind::Pdata | SectionKind::Xdata => {
            SCN_INITIALIZED_DATA | SCN_READ
        }
        SectionKind::Bss => SCN_UNINITIALIZED_DATA | SCN_READ | SCN_WRITE,
        SectionKind::Debug | SectionKind::EhFrame | SectionKind::Resource => {
            SCN_INITIALIZED_DATA | SCN_READ
        }
        SectionKind::NoteGnuStack => 0,
    };
    let align_bits = align_bits(align);
    base | align_bits
}

fn align_bits(align: u64) -> u32 {
    let mut power = 0u32;
    let mut value = 1u64;
    while value < align && power < 13 {
        value <<= 1;
        power += 1;
    }
    IMAGE_SCN_ALIGN_1 + (power << 20)
}

fn coff_reloc_type(kind: RelocKind) -> u16 {
    match kind {
        RelocKind::Pc32 | RelocKind::Plt32 => REL_REL32,
        RelocKind::Abs64 => REL_ADDR64,
        RelocKind::Abs32 => REL_ADDR32,
        RelocKind::Abs32Nb => REL_ADDR32NB,
        RelocKind::SecRel => REL_SECREL,
    }
}

fn reloc_kind_from_coff(value: u16) -> RelocKind {
    match value {
        REL_ADDR64 => RelocKind::Abs64,
        REL_ADDR32 => RelocKind::Abs32,
        REL_ADDR32NB => RelocKind::Abs32Nb,
        REL_SECREL => RelocKind::SecRel,
        _ => RelocKind::Plt32,
    }
}

/// Encode an [`ObjectFile`] as a COFF x64 relocatable.
pub fn write(object: &ObjectFile) -> Result<Vec<u8>, String> {
    let mut object = object.clone();
    object.format = ObjectFormat::CoffX64;
    for section in &mut object.sections {
        if section.kind == SectionKind::Rodata && section.name == ".rodata" {
            section.name = ".rdata".to_string();
        }
    }
    add_unwind_tables(&mut object)?;

    let ordered = object.ordered_sections();
    let section_order: Vec<usize> = ordered
        .into_iter()
        .filter(|index| object.sections[*index].kind != SectionKind::NoteGnuStack)
        .collect();
    // COFF section position -> object section index.
    let mut section_number = BTreeMap::new();
    for (position, index) in section_order.iter().enumerate() {
        section_number.insert(*index, position + 1);
    }

    // String table for long section and symbol names.
    let mut strings: Vec<u8> = Vec::new();
    let mut string_offset: BTreeMap<String, u32> = BTreeMap::new();
    let mut push_string = |text: &str, strings: &mut Vec<u8>| -> u32 {
        if let Some(offset) = string_offset.get(text) {
            return *offset;
        }
        let offset = strings.len() as u32 + 4;
        strings.extend_from_slice(text.as_bytes());
        strings.push(0);
        string_offset.insert(text.to_string(), offset);
        offset
    };
    let section_name_offsets: Vec<u32> = section_order
        .iter()
        .map(|index| {
            let name = &object.sections[*index].name;
            if name.len() <= 8 {
                0
            } else {
                push_string(name, &mut strings)
            }
        })
        .collect();

    // Symbol ordering and name encoding.
    let symbol_order = object.ordered_symbols();
    let mut symbol_names: Vec<[u8; 8]> = Vec::new();
    for index in &symbol_order {
        let name = &object.symbols[*index].name;
        let encoded = if name.len() <= 8 {
            let mut raw = [0u8; 8];
            raw[..name.len()].copy_from_slice(name.as_bytes());
            raw
        } else {
            let offset = push_string(name, &mut strings);
            if offset > 0x7fff_ffff {
                return Err("COFF string table overflow".to_string());
            }
            [0, 0, 0, 0]
                .iter()
                .copied()
                .chain(offset.to_le_bytes().iter().copied())
                .collect::<Vec<u8>>()
                .try_into()
                .map_err(|_| "internal: bad symbol name encoding".to_string())?
        };
        symbol_names.push(encoded);
    }
    let string_table_size = 4 + strings.len();

    // Raw data and relocations.
    let header_size = 20 + section_order.len() * 40;
    let mut data_offset = header_size;
    let mut raw_offsets = Vec::new();
    let mut raw_data: Vec<Vec<u8>> = Vec::new();
    for index in &section_order {
        data_offset = align_up(data_offset, 4);
        raw_offsets.push(data_offset);
        let mut data = object.sections[*index].data.clone();
        for reloc in &object.sections[*index].relocs {
            apply_addend(&mut data, reloc)?;
        }
        data_offset += data.len();
        raw_data.push(data);
    }
    let mut reloc_offset = align_up(data_offset, 4);
    let mut reloc_offsets = Vec::new();
    let mut reloc_counts = Vec::new();
    for index in &section_order {
        let relocs = &object.sections[*index].relocs;
        reloc_offsets.push(reloc_offset);
        reloc_counts.push(relocs.len());
        // Sections with more than 65,535 relocations use the COFF overflow
        // form: count 0xFFFF, IMAGE_SCN_LNK_NRELOC_OVFL and a leading dummy
        // relocation holding the real count (v0.6.16).
        let entries = if relocs.len() > 0xffff {
            relocs.len() + 1
        } else {
            relocs.len()
        };
        reloc_offset += entries * 10;
    }
    let symbol_table_offset = align_up(reloc_offset, 4);

    let mut file =
        Vec::with_capacity(symbol_table_offset + symbol_order.len() * 18 + string_table_size);
    write_u16(&mut file, COFF_MACHINE_X64);
    write_u16(&mut file, section_order.len() as u16);
    write_u32(&mut file, 0); // TimeDateStamp: deterministic
    write_u32(&mut file, symbol_table_offset as u32);
    write_u32(&mut file, symbol_order.len() as u32);
    write_u16(&mut file, 0); // SizeOfOptionalHeader
    write_u16(&mut file, 0); // Characteristics

    for (position, index) in section_order.iter().enumerate() {
        let section = &object.sections[*index];
        let name = &section.name;
        if name.len() <= 8 {
            let mut raw = [0u8; 8];
            raw[..name.len()].copy_from_slice(name.as_bytes());
            file.extend_from_slice(&raw);
        } else {
            let text = format!("/{}", section_name_offsets[position]);
            let mut raw = [0u8; 8];
            raw[..text.len().min(8)].copy_from_slice(&text.as_bytes()[..text.len().min(8)]);
            file.extend_from_slice(&raw);
        }
        write_u32(&mut file, 0); // VirtualSize
        write_u32(&mut file, 0); // VirtualAddress
        write_u32(&mut file, raw_data[position].len() as u32);
        write_u32(&mut file, raw_offsets[position] as u32);
        write_u32(&mut file, reloc_offsets[position] as u32);
        write_u32(&mut file, 0); // PointerToLinenumbers
        let overflow = reloc_counts[position] > 0xffff;
        let stored_count = if overflow { 0xffff } else { reloc_counts[position] };
        write_u16(&mut file, stored_count as u16);
        write_u16(&mut file, 0);
        let mut section_characteristics =
            characteristics(section.kind, section.align.max(1));
        if overflow {
            section_characteristics |= IMAGE_SCN_LNK_NRELOC_OVFL;
        }
        write_u32(&mut file, section_characteristics);
    }

    // Section contents.
    for (position, data) in raw_data.iter().enumerate() {
        file.resize(raw_offsets[position], 0);
        file.extend_from_slice(data);
    }
    // Relocations.
    let mut symbol_index: BTreeMap<&str, u32> = BTreeMap::new();
    for (position, index) in symbol_order.iter().enumerate() {
        symbol_index.insert(object.symbols[*index].name.as_str(), position as u32);
    }
    for (position, index) in section_order.iter().enumerate() {
        let section = &object.sections[*index];
        file.resize(reloc_offsets[position], 0);
        if section.relocs.len() > 0xffff {
            // Dummy overflow entry: VirtualAddress carries the count including
            // this entry; symbol index and type stay zero.
            write_u32(&mut file, (section.relocs.len() + 1) as u32);
            write_u32(&mut file, 0);
            write_u16(&mut file, 0);
        }
        for reloc in &section.relocs {
            let target = symbol_index.get(reloc.symbol.as_str()).ok_or_else(|| {
                format!(
                    "internal: relocation references unknown symbol `{}` in {}",
                    reloc.symbol, section.name
                )
            })?;
            write_u32(&mut file, reloc.offset as u32);
            write_u32(&mut file, *target);
            write_u16(&mut file, coff_reloc_type(reloc.kind));
        }
    }

    // Symbol table.
    file.resize(symbol_table_offset, 0);
    for (position, index) in symbol_order.iter().enumerate() {
        let symbol = &object.symbols[*index];
        file.extend_from_slice(&symbol_names[position]);
        write_u32(&mut file, symbol.value as u32);
        let section = symbol
            .section
            .and_then(|index| section_number.get(&index).copied())
            .unwrap_or(0) as i16;
        file.extend_from_slice(&section.to_le_bytes());
        write_u16(&mut file, if symbol.function { 0x20 } else { 0 });
        file.push(if symbol.global { 2 } else { 3 });
        file.push(0); // NumberOfAuxSymbols
    }

    // String table.
    write_u32(&mut file, string_table_size as u32);
    file.extend_from_slice(&strings);
    Ok(file)
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

fn apply_addend(data: &mut [u8], reloc: &Relocation) -> Result<(), String> {
    let offset = reloc.offset as usize;
    match reloc.kind {
        RelocKind::Pc32
        | RelocKind::Plt32
        | RelocKind::Abs32
        | RelocKind::Abs32Nb
        | RelocKind::SecRel => {
            let field = data
                .get_mut(offset..offset + 4)
                .ok_or_else(|| "relocation offset outside section".to_string())?;
            let value =
                i32::from_le_bytes([field[0], field[1], field[2], field[3]]) as i64 + reloc.addend;
            field.copy_from_slice(&(value as i32).to_le_bytes());
        }
        RelocKind::Abs64 => {
            let field = data
                .get_mut(offset..offset + 8)
                .ok_or_else(|| "relocation offset outside section".to_string())?;
            let mut raw = [0u8; 8];
            raw.copy_from_slice(field);
            let value = u64::from_le_bytes(raw) as i64 + reloc.addend;
            field.copy_from_slice(&(value as u64).to_le_bytes());
        }
    }
    Ok(())
}

/// Add `.pdata`/`.xdata` entries for x86-64 functions.
fn add_unwind_tables(object: &mut ObjectFile) -> Result<(), String> {
    let Some(text_index) = object
        .sections
        .iter()
        .position(|section| section.kind == SectionKind::Text)
    else {
        return Ok(());
    };
    let mut functions: Vec<usize> = object
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.function && symbol.section == Some(text_index))
        .map(|(index, _)| index)
        .collect();
    if functions.is_empty() {
        return Ok(());
    }
    functions.sort_by(|left, right| {
        object.symbols[*left]
            .value
            .cmp(&object.symbols[*right].value)
            .then_with(|| object.symbols[*left].name.cmp(&object.symbols[*right].name))
    });

    let pdata_index = object.section_index(".pdata", SectionKind::Pdata);
    let xdata_index = object.section_index(".xdata", SectionKind::Xdata);
    object.sections[pdata_index].align = 4;
    object.sections[xdata_index].align = 4;

    // Build unwind entries first, then the corresponding pdata records.
    let mut pending: Vec<(String, u32, u32)> = Vec::new();
    for index in functions {
        let (name, size, stack_size, prologue_size) = {
            let symbol = &object.symbols[index];
            (
                symbol.name.clone(),
                symbol.size.max(1) as u32,
                symbol.stack_size,
                symbol.prologue_size,
            )
        };
        let unwind_info = encode_unwind_info(stack_size, prologue_size);
        let xdata = &mut object.sections[xdata_index];
        xdata.data.resize(align_up(xdata.data.len(), 4), 0);
        let unwind_offset = xdata.data.len() as u32;
        xdata.data.extend_from_slice(&unwind_info);
        let label = format!(".Lxdata{unwind_offset}");
        object.symbols.push(Symbol {
            name: label,
            section: Some(xdata_index),
            value: unwind_offset as u64,
            size: unwind_info.len() as u64,
            global: false,
            function: false,
            prologue_size: 0,
            stack_size: 0,
        });
        pending.push((name, size, unwind_offset));
    }

    for (name, size, unwind_offset) in pending {
        let xdata_label = format!(".Lxdata{unwind_offset}");
        let pdata = &mut object.sections[pdata_index];
        let offset = pdata.data.len() as u64;
        pdata.data.extend_from_slice(&[0u8; 12]);
        // COFF relocation semantics: result = symbol value + field contents.
        // `BeginAddress` points at the function symbol itself, `EndAddress` is
        // the same symbol plus the function size.
        pdata.relocs.push(Relocation {
            offset,
            symbol: name.clone(),
            kind: RelocKind::Abs32Nb,
            addend: 0,
        });
        pdata.relocs.push(Relocation {
            offset: offset + 4,
            symbol: name,
            kind: RelocKind::Abs32Nb,
            addend: size as i64,
        });
        pdata.relocs.push(Relocation {
            offset: offset + 8,
            symbol: xdata_label,
            kind: RelocKind::Abs32Nb,
            addend: 0,
        });
    }
    Ok(())
}

/// Minimal `UNWIND_INFO` for `push rbp; mov rbp, rsp; sub rsp, N` (v0.5 M22X).
///
/// Windows x64 stores unwind codes in the order the unwinder undoes the
/// prologue, i.e. by descending `CodeOffset`, and each `CodeOffset` is the end
/// of the instruction in the prologue (`push rbp` ends at 1, `mov rbp, rsp` at
/// 4, the stack allocation at the end of the prologue). `UWOP_ALLOC_LARGE`
/// consumes one extra slot, which must be included in `CountOfCodes`.
fn encode_unwind_info(stack_size: u32, prologue_size: u32) -> Vec<u8> {
    let prologue = if prologue_size == 0 {
        4 + if stack_size > 0 { 4 } else { 0 }
    } else {
        prologue_size
    };
    let prologue = prologue.min(255) as u8;

    // (instruction-end offset, unwind operation, operation info, extra slot)
    let mut codes: Vec<(u8, u8, u8, Option<u16>)> = Vec::new();
    if stack_size > 0 {
        if stack_size <= 128 && stack_size % 8 == 0 {
            codes.push((prologue, 2, ((stack_size / 8) - 1) as u8, None)); // UWOP_ALLOC_SMALL
        } else {
            codes.push((prologue, 1, 0, Some((stack_size / 8) as u16))); // UWOP_ALLOC_LARGE
        }
    }
    codes.push((4, 3, 0, None)); // UWOP_SET_FPREG
    codes.push((1, 0, 5, None)); // UWOP_PUSH_NONVOL rbp

    // `UWOP_ALLOC_LARGE` with a u16 size occupies two code slots.
    let count: u8 = codes
        .iter()
        .map(
            |(_, op, info, _)| {
                if *op == 1 && *info == 0 {
                    2u8
                } else {
                    1u8
                }
            },
        )
        .sum();

    // FrameRegister 5 (`rbp`) in the low nibble, FrameOffset 0 in the high one.
    let frame = 0x05;
    let mut out = vec![1u8, prologue, count, frame];
    for (offset, op_info, info, extra) in &codes {
        out.push(*offset);
        out.push((info << 4) | op_info);
        if let Some(extra) = extra {
            out.extend_from_slice(&extra.to_le_bytes());
        }
    }
    out
}

/// Parse a COFF x64 object back into the shared model.
pub fn read(bytes: &[u8]) -> Result<ObjectFile, String> {
    if bytes.len() < 20 {
        return Err("truncated COFF header".to_string());
    }
    let machine = read_u16(bytes, 0)?;
    if machine != COFF_MACHINE_X64 {
        return Err(format!("unsupported COFF machine 0x{machine:04x}"));
    }
    let section_count = read_u16(bytes, 2)? as usize;
    let symbol_pointer = read_u32(bytes, 8)? as usize;
    let symbol_count = read_u32(bytes, 12)? as usize;

    let string_table_size =
        read_u32(bytes, symbol_pointer + symbol_count * 18).unwrap_or(4) as usize;
    let string_table = bytes
        .get(
            symbol_pointer + symbol_count * 18
                ..symbol_pointer + symbol_count * 18 + string_table_size,
        )
        .unwrap_or(&[]);

    let mut object = ObjectFile::new(ObjectFormat::CoffX64);
    let mut raw = Vec::new();
    for index in 0..section_count {
        let base = 20 + index * 40;
        let name_raw = bytes
            .get(base..base + 8)
            .ok_or_else(|| format!("truncated section header {index}"))?;
        let name = if name_raw[0] == b'/' {
            let text = std::str::from_utf8(&name_raw[1..])
                .map_err(|_| "invalid section name".to_string())?
                .trim_end_matches('\0');
            let offset = text
                .parse::<usize>()
                .map_err(|_| format!("invalid COFF long section name `{}`", text))?;
            // `string_table` starts at the 4-byte size header; COFF offsets are
            // relative to that same origin, so no additional subtraction.
            if offset < string_table.len() {
                cstr_at(string_table, offset)
            } else {
                return Err(format!("COFF long section name `{text}` is out of range"));
            }
        } else {
            let end = name_raw.iter().position(|byte| *byte == 0).unwrap_or(8);
            String::from_utf8_lossy(&name_raw[..end]).into_owned()
        };
        let size = read_u32(bytes, base + 16)? as usize;
        let data_pointer = read_u32(bytes, base + 20)? as usize;
        let reloc_pointer = read_u32(bytes, base + 24)? as usize;
        let reloc_count = read_u16(bytes, base + 32)? as usize;
        let characteristics = read_u32(bytes, base + 36)?;
        let reloc_overflow =
            (characteristics & IMAGE_SCN_LNK_NRELOC_OVFL) != 0;
        let data = bytes
            .get(data_pointer..data_pointer + size)
            .ok_or_else(|| format!("truncated section {name}"))?
            .to_vec();
        let kind = kind_from_name(&name);
        let mut align = 1u64;
        let align_field = (characteristics >> 20) & 0xf;
        if align_field >= 1 && align_field <= 13 {
            align = 1u64 << (align_field - 1);
        }
        object.sections.push(Section {
            name,
            kind,
            align,
            data,
            relocs: Vec::new(),
        });
        raw.push((reloc_pointer, reloc_count, reloc_overflow));
    }

    // Symbol table.
    let mut symbols = Vec::new();
    let mut raw_names: Vec<String> = Vec::new();
    for index in 0..symbol_count {
        let base = symbol_pointer + index * 18;
        let name_raw = bytes
            .get(base..base + 8)
            .ok_or_else(|| "truncated symbol".to_string())?;
        let name = if name_raw[..4] == [0, 0, 0, 0] {
            let offset = read_u32(bytes, base + 4)? as usize;
            // COFF string-table offsets include the 4-byte size header, which
            // is exactly where `string_table` begins.
            if offset < string_table.len() {
                cstr_at(string_table, offset)
            } else {
                return Err(format!(
                    "COFF long symbol name offset {offset} is out of range"
                ));
            }
        } else {
            let end = name_raw.iter().position(|byte| *byte == 0).unwrap_or(8);
            String::from_utf8_lossy(&name_raw[..end]).into_owned()
        };
        let value = read_u32(bytes, base + 8)? as u64;
        let section_number = read_u16(bytes, base + 12)? as i16;
        let symbol_type = read_u16(bytes, base + 14)?;
        let storage_class = bytes[base + 16];
        let aux = bytes[base + 17] as usize;
        raw_names.push(name.clone());
        symbols.push(Symbol {
            name,
            section: if section_number > 0 {
                Some(section_number as usize - 1)
            } else {
                None
            },
            value,
            size: 0,
            global: storage_class == 2,
            function: symbol_type == 0x20,
            prologue_size: 0,
            stack_size: 0,
        });
        // Skip auxiliary records (they are not symbols).
        for _ in 0..aux {
            raw_names.push(String::new());
            symbols.push(Symbol::undefined(String::new()));
        }
    }

    // Relocations refer to raw symbol indices, including aux records.
    for (section_index, (pointer, count, overflow)) in raw.iter().enumerate() {
        let (start, real_count) = if *overflow {
            // Leading dummy relocation stores the real count including
            // itself; real entries follow it (v0.6.16).
            let total = read_u32(bytes, *pointer)? as usize;
            (*pointer + 10, total.saturating_sub(1))
        } else {
            (*pointer, *count)
        };
        for entry in 0..real_count {
            let base = start + entry * 10;
            let offset = read_u32(bytes, base)? as u64;
            let symbol_index = read_u32(bytes, base + 4)? as usize;
            let kind = reloc_kind_from_coff(read_u16(bytes, base + 8)?);
            let symbol = raw_names.get(symbol_index).cloned().unwrap_or_default();
            object.sections[section_index].relocs.push(Relocation {
                offset,
                symbol,
                kind,
                addend: 0,
            });
        }
    }

    object.symbols = symbols
        .into_iter()
        .zip(raw_names)
        .filter_map(|(mut symbol, name)| {
            if symbol.name.is_empty() && !name.is_empty() {
                symbol.name = name;
            }
            if symbol.name.is_empty() {
                None
            } else {
                Some(symbol)
            }
        })
        .collect();
    Ok(object)
}

fn kind_from_name(name: &str) -> SectionKind {
    match name {
        ".text" => SectionKind::Text,
        ".data" => SectionKind::Data,
        ".rdata" | ".rodata" => SectionKind::Rodata,
        ".bss" => SectionKind::Bss,
        ".pdata" => SectionKind::Pdata,
        ".xdata" => SectionKind::Xdata,
        ".eh_frame" => SectionKind::EhFrame,
        ".rsrc" => SectionKind::Resource,
        _ => SectionKind::Debug,
    }
}
