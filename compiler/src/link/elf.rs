//! ELF64 executable writer for `tess-link` (v0.5 M22A/M22B).
//!
//! Static images are non-PIE `ET_EXEC` with page-aligned `PT_LOAD` segments and
//! a single `PT_GNU_STACK` (read/write, non-executable); no interpreter or
//! dynamic section is written. When the link pulls libc imports (M22B) an
//! additional `PT_INTERP` and `PT_DYNAMIC` describe the interpreter path and
//! dynamic table already placed inside the read-only segment. No section table,
//! timestamp or build-id is written, so identical inputs produce byte-identical
//! output.

/// ELF program header flag: executable.
pub const PF_X: u32 = 0x1;
/// ELF program header flag: writable.
pub const PF_W: u32 = 0x2;
/// ELF program header flag: readable.
pub const PF_R: u32 = 0x4;

const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_LOAD: u32 = 1;
const PT_GNU_STACK: u32 = 0x6474_e551;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
const PAGE: u64 = 0x1000;

/// One loaded segment of the final image.
#[derive(Debug, Clone)]
pub struct LoadSegment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
    pub data: Vec<u8>,
}

/// Location of an auxiliary header region (interpreter path or dynamic table)
/// that already lives inside one of the [`LoadSegment`]s.
#[derive(Debug, Clone, Copy)]
pub struct AuxRegion {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
}

/// One file-only section written after the load segments (v0.5 M22E).
#[derive(Debug, Clone)]
pub struct FileSection {
    pub name: String,
    pub align: u64,
    pub data: Vec<u8>,
}

/// Encode a static `ET_EXEC` image (no interpreter, no dynamic segment).
pub fn write_executable(entry: u64, segments: &[LoadSegment]) -> Result<Vec<u8>, String> {
    write_image(entry, segments, None, None, None, &[])
}

/// Static image plus file-only debug/unwind sections (v0.5 M22E).
pub fn write_executable_with_sections(
    entry: u64,
    segments: &[LoadSegment],
    sections: &[FileSection],
) -> Result<Vec<u8>, String> {
    write_image(entry, segments, None, None, None, sections)
}

/// Encode a dynamically linked `ET_EXEC` image with `PT_INTERP` and
/// `PT_DYNAMIC`.
///
/// `header_vaddr` maps the ELF header and program headers as a read-only
/// `PT_LOAD`; the kernel derives `AT_PHDR` from the first loadable segment, and
/// the dynamic loader reads the program headers through it.
pub fn write_dynamic_executable(
    entry: u64,
    segments: &[LoadSegment],
    header_vaddr: u64,
    interp: AuxRegion,
    dynamic: AuxRegion,
) -> Result<Vec<u8>, String> {
    write_image(
        entry,
        segments,
        Some(header_vaddr),
        Some(interp),
        Some(dynamic),
        &[],
    )
}

/// Dynamic image plus file-only debug/unwind sections (v0.5 M22E).
pub fn write_dynamic_executable_with_sections(
    entry: u64,
    segments: &[LoadSegment],
    header_vaddr: u64,
    interp: AuxRegion,
    dynamic: AuxRegion,
    sections: &[FileSection],
) -> Result<Vec<u8>, String> {
    write_image(
        entry,
        segments,
        Some(header_vaddr),
        Some(interp),
        Some(dynamic),
        sections,
    )
}

/// One mapped section described by the shared-library section table.
#[derive(Debug, Clone)]
pub struct SectionSpec {
    pub name: String,
    pub sh_type: u32,
    pub sh_flags: u64,
    pub addr: u64,
    pub offset: u64,
    pub size: u64,
    pub link: u32,
    pub info: u32,
    pub align: u64,
    pub entsize: u64,
}

/// Encode an `ET_DYN` shared object (v0.5 M22F).
///
/// The ELF header and program headers are covered by a read-only `PT_LOAD` at
/// virtual address 0 so the loader derives a standard load bias. A
/// `PT_DYNAMIC` points at `dynamic`, which must already live inside a loadable
/// segment; `sections` describes the section header table (mapped sections point
/// into the load segments). No `PT_INTERP`, timestamp or build-id is written.
pub fn write_shared_object(
    entry: u64,
    segments: &[LoadSegment],
    dynamic: AuxRegion,
    sections: &[SectionSpec],
) -> Result<Vec<u8>, String> {
    if segments.is_empty() {
        return Err("no loadable segments (input objects contain no .text/.data)".to_string());
    }
    let phnum = segments.len() + 3; // header PT_LOAD + PT_DYNAMIC + PT_GNU_STACK
    let header_end = ELF_HEADER_SIZE + phnum * PROGRAM_HEADER_SIZE;

    for segment in segments {
        if segment.data.len() as u64 != segment.filesz {
            return Err("internal: segment data length does not match filesz".to_string());
        }
        if segment.filesz > segment.memsz {
            return Err("internal: segment filesz exceeds memsz".to_string());
        }
        if segment.offset < header_end as u64 {
            return Err(format!(
                "segment at {:#x} overlaps the ELF header/program headers",
                segment.offset
            ));
        }
        if segment.offset % PAGE != segment.vaddr % PAGE {
            return Err("segment offset and address are not page-congruent".to_string());
        }
    }
    if dynamic.filesz == 0 || dynamic.offset < header_end as u64 {
        return Err("dynamic region is empty or overlaps the headers".to_string());
    }
    let inside = segments.iter().any(|segment| {
        dynamic.offset >= segment.offset
            && dynamic.offset + dynamic.filesz <= segment.offset + segment.filesz
    });
    if !inside {
        return Err("dynamic region is not covered by a PT_LOAD segment".to_string());
    }

    let mut file = vec![0u8; header_end];

    // ELF header: shared object.
    file[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    file[4] = 2; // ELFCLASS64
    file[5] = 1; // little endian
    file[6] = 1; // version
    file[7] = 0; // System V ABI
    put_u16(&mut file, 16, ET_DYN);
    put_u16(&mut file, 18, EM_X86_64);
    put_u32(&mut file, 20, 1); // e_version
    put_u64(&mut file, 24, entry);
    put_u64(&mut file, 32, ELF_HEADER_SIZE as u64); // e_phoff
    put_u64(&mut file, 40, 0); // e_shoff (patched below)
    put_u32(&mut file, 48, 0); // e_flags
    put_u16(&mut file, 52, ELF_HEADER_SIZE as u16);
    put_u16(&mut file, 54, PROGRAM_HEADER_SIZE as u16);
    put_u16(&mut file, 56, phnum as u16);
    put_u16(&mut file, 58, 64); // e_shentsize
    put_u16(&mut file, 60, 0); // e_shnum (patched below)
    put_u16(&mut file, 62, 0); // e_shstrndx (patched below)

    let mut offset = ELF_HEADER_SIZE;
    write_program_header(
        &mut file[offset..offset + PROGRAM_HEADER_SIZE],
        PT_LOAD,
        PF_R,
        0,
        0,
        header_end as u64,
        header_end as u64,
        PAGE,
    );
    offset += PROGRAM_HEADER_SIZE;
    for segment in segments {
        write_program_header(
            &mut file[offset..offset + PROGRAM_HEADER_SIZE],
            PT_LOAD,
            segment.flags,
            segment.offset,
            segment.vaddr,
            segment.filesz,
            segment.memsz,
            PAGE,
        );
        offset += PROGRAM_HEADER_SIZE;
    }
    write_program_header(
        &mut file[offset..offset + PROGRAM_HEADER_SIZE],
        PT_DYNAMIC,
        PF_R,
        dynamic.offset,
        dynamic.vaddr,
        dynamic.filesz,
        dynamic.filesz,
        8,
    );
    offset += PROGRAM_HEADER_SIZE;
    write_program_header(
        &mut file[offset..offset + PROGRAM_HEADER_SIZE],
        PT_GNU_STACK,
        PF_R | PF_W,
        0,
        0,
        0,
        0,
        0x10,
    );

    for segment in segments {
        let start = segment.offset as usize;
        let end = start
            .checked_add(segment.data.len())
            .ok_or_else(|| "segment offset overflow".to_string())?;
        if file.len() < end {
            file.resize(end, 0);
        }
        file[start..end].copy_from_slice(&segment.data);
    }

    // Section header table for the mapped segments and dynamic tables.
    let mut shstrtab = vec![0u8];
    let mut name_offsets = Vec::with_capacity(sections.len());
    for section in sections {
        name_offsets.push(shstrtab.len() as u32);
        shstrtab.extend_from_slice(section.name.as_bytes());
        shstrtab.push(0);
    }
    let shstrtab_name = shstrtab.len() as u32;
    shstrtab.extend_from_slice(b".shstrtab\0");
    let shstrtab_offset = file.len() as u64;
    file.extend_from_slice(&shstrtab);

    let section_table_offset = align_up_usize(file.len(), 8);
    let count = 1 + sections.len() + 1;
    file.resize(section_table_offset + count * 64, 0);
    put_u64(&mut file, 40, section_table_offset as u64);
    put_u16(&mut file, 60, count as u16);
    put_u16(&mut file, 62, (count - 1) as u16);

    let base = section_table_offset;
    for (index, section) in sections.iter().enumerate() {
        if section.offset + section.size > file.len() as u64 {
            return Err(format!(
                "section `{}` extends past the rebuilt file",
                section.name
            ));
        }
        let header = base + (index + 1) * 64;
        put_u32(&mut file, header, name_offsets[index]);
        put_u32(&mut file, header + 4, section.sh_type);
        put_u64(&mut file, header + 8, section.sh_flags);
        put_u64(&mut file, header + 16, section.addr);
        put_u64(&mut file, header + 24, section.offset);
        put_u64(&mut file, header + 32, section.size);
        put_u32(&mut file, header + 40, section.link);
        put_u32(&mut file, header + 44, section.info);
        put_u64(&mut file, header + 48, section.align.max(1));
        put_u64(&mut file, header + 56, section.entsize);
    }
    let shstr_header = base + (count - 1) * 64;
    put_u32(&mut file, shstr_header, shstrtab_name);
    put_u32(&mut file, shstr_header + 4, 3); // SHT_STRTAB
    put_u64(&mut file, shstr_header + 24, shstrtab_offset);
    put_u64(&mut file, shstr_header + 32, shstrtab.len() as u64);
    put_u64(&mut file, shstr_header + 48, 1);

    Ok(file)
}

fn write_image(
    entry: u64,
    segments: &[LoadSegment],
    header_vaddr: Option<u64>,
    interp: Option<AuxRegion>,
    dynamic: Option<AuxRegion>,
    sections: &[FileSection],
) -> Result<Vec<u8>, String> {
    if segments.is_empty() {
        return Err("no loadable segments (input objects contain no .text/.data)".to_string());
    }
    let auxiliary = interp.is_some() as usize + dynamic.is_some() as usize;
    let header_load = header_vaddr.is_some() as usize;
    let phnum = segments.len() + 1 + auxiliary + header_load; // one PT_GNU_STACK
    let header_end = ELF_HEADER_SIZE + phnum * PROGRAM_HEADER_SIZE;

    for segment in segments {
        if segment.data.len() as u64 != segment.filesz {
            return Err("internal: segment data length does not match filesz".to_string());
        }
        if segment.filesz > segment.memsz {
            return Err("internal: segment filesz exceeds memsz".to_string());
        }
        if segment.offset < header_end as u64 {
            return Err(format!(
                "segment at {:#x} overlaps the ELF header/program headers",
                segment.offset
            ));
        }
        if segment.offset % PAGE != segment.vaddr % PAGE {
            return Err("segment offset and address are not page-congruent".to_string());
        }
    }
    for (label, region) in [("interpreter", interp), ("dynamic", dynamic)]
        .into_iter()
        .filter_map(|(label, region)| region.map(|region| (label, region)))
    {
        if region.filesz == 0 || region.offset < header_end as u64 {
            return Err(format!("{label} region is empty or overlaps the headers"));
        }
        let inside = segments.iter().any(|segment| {
            region.offset >= segment.offset
                && region.offset + region.filesz <= segment.offset + segment.filesz
        });
        if !inside {
            return Err(format!(
                "{label} region is not covered by a PT_LOAD segment"
            ));
        }
    }

    let mut file = vec![0u8; header_end];

    // ELF header.
    file[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    file[4] = 2; // ELFCLASS64
    file[5] = 1; // little endian
    file[6] = 1; // version
    file[7] = 0; // System V ABI
    file[8] = 0; // ABI version
    put_u16(&mut file, 16, ET_EXEC);
    put_u16(&mut file, 18, EM_X86_64);
    put_u32(&mut file, 20, 1); // e_version
    put_u64(&mut file, 24, entry);
    put_u64(&mut file, 32, ELF_HEADER_SIZE as u64); // e_phoff
    put_u64(&mut file, 40, 0); // e_shoff (patched when sections are present)
    put_u32(&mut file, 48, 0); // e_flags
    put_u16(&mut file, 52, ELF_HEADER_SIZE as u16);
    put_u16(&mut file, 54, PROGRAM_HEADER_SIZE as u16);
    put_u16(&mut file, 56, phnum as u16);
    put_u16(&mut file, 58, if sections.is_empty() { 0 } else { 64 }); // e_shentsize
    put_u16(&mut file, 60, 0); // e_shnum (patched below)
    put_u16(&mut file, 62, 0); // e_shstrndx (patched below)

    // Program headers: interpreter first, then loads, dynamic table, stack.
    let mut offset = ELF_HEADER_SIZE;
    if let Some(region) = interp {
        write_program_header(
            &mut file[offset..offset + PROGRAM_HEADER_SIZE],
            PT_INTERP,
            PF_R,
            region.offset,
            region.vaddr,
            region.filesz,
            region.filesz,
            1,
        );
        offset += PROGRAM_HEADER_SIZE;
    }
    if let Some(vaddr) = header_vaddr {
        write_program_header(
            &mut file[offset..offset + PROGRAM_HEADER_SIZE],
            PT_LOAD,
            PF_R,
            0,
            vaddr,
            header_end as u64,
            header_end as u64,
            PAGE,
        );
        offset += PROGRAM_HEADER_SIZE;
    }
    for segment in segments {
        write_program_header(
            &mut file[offset..offset + PROGRAM_HEADER_SIZE],
            PT_LOAD,
            segment.flags,
            segment.offset,
            segment.vaddr,
            segment.filesz,
            segment.memsz,
            PAGE,
        );
        offset += PROGRAM_HEADER_SIZE;
    }
    if let Some(region) = dynamic {
        write_program_header(
            &mut file[offset..offset + PROGRAM_HEADER_SIZE],
            PT_DYNAMIC,
            PF_R,
            region.offset,
            region.vaddr,
            region.filesz,
            region.filesz,
            8,
        );
        offset += PROGRAM_HEADER_SIZE;
    }
    write_program_header(
        &mut file[offset..offset + PROGRAM_HEADER_SIZE],
        PT_GNU_STACK,
        PF_R | PF_W,
        0,
        0,
        0,
        0,
        0x10,
    );

    for segment in segments {
        let start = segment.offset as usize;
        let end = start
            .checked_add(segment.data.len())
            .ok_or_else(|| "segment offset overflow".to_string())?;
        if file.len() < end {
            file.resize(end, 0);
        }
        file[start..end].copy_from_slice(&segment.data);
    }

    if !sections.is_empty() {
        // File-only sections are appended after the load segments and
        // described by a section header table so debuggers can find them.
        let mut offsets = Vec::with_capacity(sections.len());
        for section in sections {
            let align = section.align.max(1) as usize;
            let offset = align_up_usize(file.len(), align);
            file.resize(offset, 0);
            file.extend_from_slice(&section.data);
            offsets.push(offset as u64);
        }

        let mut shstrtab = vec![0u8];
        let mut name_offsets = Vec::with_capacity(sections.len());
        for section in sections {
            name_offsets.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(section.name.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let shstrtab_offset = file.len() as u64;
        file.extend_from_slice(&shstrtab);

        let section_table_offset = align_up_usize(file.len(), 8);
        let count = 1 + sections.len() + 1;
        file.resize(section_table_offset + count * 64, 0);
        put_u64(&mut file, 40, section_table_offset as u64);
        put_u16(&mut file, 60, count as u16);
        put_u16(&mut file, 62, (count - 1) as u16);

        let base = section_table_offset;
        for (index, section) in sections.iter().enumerate() {
            let header = base + (index + 1) * 64;
            put_u32(&mut file, header, name_offsets[index]);
            put_u32(&mut file, header + 4, 1); // SHT_PROGBITS
            put_u64(&mut file, header + 8, 0); // sh_flags
            put_u64(&mut file, header + 16, 0); // sh_addr
            put_u64(&mut file, header + 24, offsets[index]);
            put_u64(&mut file, header + 32, section.data.len() as u64);
            put_u64(&mut file, header + 48, section.align.max(1));
        }
        let shstr_header = base + (count - 1) * 64;
        put_u32(&mut file, shstr_header, shstrtab_name);
        put_u32(&mut file, shstr_header + 4, 3); // SHT_STRTAB
        put_u64(&mut file, shstr_header + 24, shstrtab_offset);
        put_u64(&mut file, shstr_header + 32, shstrtab.len() as u64);
        put_u64(&mut file, shstr_header + 48, 1);
    }

    Ok(file)
}

fn align_up_usize(value: usize, align: usize) -> usize {
    if align <= 1 {
        value
    } else {
        (value + align - 1) & !(align - 1)
    }
}

#[allow(clippy::too_many_arguments)]
fn write_program_header(
    out: &mut [u8],
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
) {
    put_u32(out, 0, p_type);
    put_u32(out, 4, p_flags);
    put_u64(out, 8, p_offset);
    put_u64(out, 16, p_vaddr);
    put_u64(out, 24, p_vaddr); // p_paddr
    put_u64(out, 32, p_filesz);
    put_u64(out, 40, p_memsz);
    put_u64(out, 48, p_align);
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
