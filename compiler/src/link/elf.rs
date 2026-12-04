//! Static ELF64 executable writer for `tess-link` (v0.5 M22A).
//!
//! The image is a non-PIE `ET_EXEC` with page-aligned `PT_LOAD` segments and a
//! single `PT_GNU_STACK` (read/write, non-executable). No interpreter, dynamic
//! section, section table, timestamp or build-id is written, so identical
//! inputs produce byte-identical output.

/// ELF program header flag: executable.
pub const PF_X: u32 = 0x1;
/// ELF program header flag: writable.
pub const PF_W: u32 = 0x2;
/// ELF program header flag: readable.
pub const PF_R: u32 = 0x4;

const PT_LOAD: u32 = 1;
const PT_GNU_STACK: u32 = 0x6474_e551;
const ET_EXEC: u16 = 2;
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

/// Encode an `ET_EXEC` image.
pub fn write_executable(entry: u64, segments: &[LoadSegment]) -> Result<Vec<u8>, String> {
    if segments.is_empty() {
        return Err("no loadable segments (input objects contain no .text/.data)".to_string());
    }
    let phnum = segments.len() + 1; // one PT_GNU_STACK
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
    put_u64(&mut file, 40, 0); // e_shoff
    put_u32(&mut file, 48, 0); // e_flags
    put_u16(&mut file, 52, ELF_HEADER_SIZE as u16);
    put_u16(&mut file, 54, PROGRAM_HEADER_SIZE as u16);
    put_u16(&mut file, 56, phnum as u16);
    put_u16(&mut file, 58, 0); // e_shentsize
    put_u16(&mut file, 60, 0); // e_shnum
    put_u16(&mut file, 62, 0); // e_shstrndx

    // Program headers.
    let mut offset = ELF_HEADER_SIZE;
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

    Ok(file)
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
