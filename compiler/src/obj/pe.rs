//! Read-only PE32+ image, export-directory and unwind-table reader (v0.5
//! M22N/M22T/M22X).
//!
//! `abi verify --library` uses this module to inspect Windows DLLs without
//! loading them or invoking a C compiler. Only x86-64 PE32+ DLL images with a
//! section table and an export directory are accepted; everything else fails
//! closed with a stable error message. No timestamp or absolute path is read
//! into any output, so two reads of the same image are byte-identical.
//!
//! M22T adds [`read_image`] for PE executables (debug builds carry `.debug_*`
//! sections) and resolves `/offset` long section names through the trailing
//! COFF string table referenced by `PointerToSymbolTable`.
//!
//! M22X parses and statically validates the structured-exception tables
//! (`.pdata` / `.xdata`) during every read: `RUNTIME_FUNCTION` ranges must be
//! sorted and executable, and every `UNWIND_INFO`/`UNWIND_CODE` record must be
//! well-formed (operation, slot count, descending code offsets, optional
//! `UNW_FLAG_CHAININFO` record). No machine code is disassembled.

use super::{cstr_at, read_u16, read_u32, read_u64};

/// `IMAGE_NT_OPTIONAL_HDR64_MAGIC` (PE32+) in the optional header.
const PE32_PLUS_MAGIC: u16 = 0x20b;
/// `IMAGE_FILE_DLL` in the COFF file-header characteristics.
const IMAGE_FILE_DLL: u16 = 0x2000;
/// `IMAGE_SCN_MEM_EXECUTE` in a section header.
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
/// Export directory is data-directory entry 0.
const EXPORT_DIRECTORY_INDEX: usize = 0;
/// Exception directory is data-directory entry 3.
const EXCEPTION_DIRECTORY_INDEX: usize = 3;
/// Offset of `DataDirectory` inside a PE32+ optional header.
const DATA_DIRECTORY_OFFSET: usize = 112;
/// Size of one `IMAGE_DATA_DIRECTORY` entry.
const DATA_DIRECTORY_SIZE: usize = 8;
/// Size of `IMAGE_EXPORT_DIRECTORY`.
const EXPORT_DIRECTORY_SIZE: usize = 40;
/// Size of one `RUNTIME_FUNCTION` record (`.pdata`).
const RUNTIME_FUNCTION_SIZE: usize = 12;
/// Size of the `UNWIND_INFO` header before the `UNWIND_CODE` array.
const UNWIND_INFO_HEADER_SIZE: usize = 4;
/// `UNWIND_INFO.Version` occupies the low three bits.
const UNWIND_VERSION_MASK: u8 = 0x07;
/// `UNW_FLAG_CHAININFO` in the high five bits of the first byte.
const UNW_FLAG_CHAININFO: u8 = 0x04;
/// Maximum chained-unwind depth accepted while validating (guards cycles).
const UNWIND_CHAIN_LIMIT: usize = 8;

/// One section of a PE32+ image.
#[derive(Debug, Clone)]
pub struct PeSection {
    /// Section name (COFF images use at most eight bytes).
    pub name: String,
    /// Relative virtual address where the section is mapped.
    pub virtual_address: u32,
    /// Size of the section in memory.
    pub virtual_size: u32,
    /// Size of the section's raw data in the file.
    pub raw_size: u32,
    /// File offset of the section's raw data.
    pub raw_offset: u32,
    /// `IMAGE_SCN_*` characteristics.
    pub characteristics: u32,
    /// Raw bytes (empty for zero-filled sections).
    pub data: Vec<u8>,
}

impl PeSection {
    /// Whether the section is executable (`IMAGE_SCN_MEM_EXECUTE`).
    pub fn executable(&self) -> bool {
        self.characteristics & SCN_MEM_EXECUTE != 0
    }

    fn contains_rva(&self, rva: u32) -> bool {
        if rva < self.virtual_address {
            return false;
        }
        let delta = (rva - self.virtual_address) as u64;
        delta < self.virtual_size.max(self.raw_size) as u64
    }
}

/// One named export from a PE32+ export directory.
#[derive(Debug, Clone)]
pub struct PeExport {
    /// Exported symbol name.
    pub name: String,
    /// Function RVA (zero for an ordinal-only entry).
    pub rva: u32,
    /// 1-based ordinal (`Base + name index`).
    pub ordinal: u32,
    /// Whether the RVA falls inside an executable section.
    pub function: bool,
}

/// One decoded `UNWIND_CODE` slot (v0.5 M22X).
///
/// `extra` carries the second slot of the operations that embed a 16/32-bit
/// value (`UWOP_ALLOC_LARGE`, `UWOP_SAVE_NONVOL*`, `UWOP_SAVE_XMM128*`); slot
/// accounting follows the PE/COFF convention where those extra slots are
/// included in `UNWIND_INFO.CountOfCodes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwindCode {
    /// Offset from the start of the function to the end of the prologue
    /// instruction (Windows x64 records instruction end offsets).
    pub offset: u8,
    /// `UWOP_*` operation number.
    pub op: u8,
    /// Operation info (register number or small stack size).
    pub info: u8,
    /// Extra slot value for operations that need one.
    pub extra: Option<u32>,
}

/// One validated `UNWIND_INFO` record (v0.5 M22X).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwindInfo {
    /// `UNWIND_INFO.Version` (1 or 2).
    pub version: u8,
    /// `UNWIND_INFO.Flags` (`UNW_FLAG_EHANDLER`/`UHANDLER`/`CHAININFO`).
    pub flags: u8,
    /// Size of the prologue in bytes (sum of the code offsets' upper bound).
    pub prolog_size: u8,
    /// Raw `UNWIND_INFO.CountOfCodes` (includes extra slots of `UWOP_ALLOC_LARGE`
    /// and the `UWOP_SAVE_*` operations).
    pub code_slots: u8,
    /// Nonvolatile frame register (0 when no frame pointer is used).
    pub frame_register: u8,
    /// Scaled frame offset (`UNWIND_INFO.FrameOffset`).
    pub frame_offset: u8,
    /// Decoded unwind codes in descending offset order.
    pub codes: Vec<UnwindCode>,
    /// Chained `RUNTIME_FUNCTION` when `UNW_FLAG_CHAININFO` is set.
    pub chained: Option<ChainedFunction>,
}

/// The chain record attached to an `UNW_FLAG_CHAININFO` unwind entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainedFunction {
    /// Start RVA of the primary function this entry chains to.
    pub begin: u32,
    /// End RVA (exclusive) of the primary function.
    pub end: u32,
    /// RVA of the primary function's `UNWIND_INFO`.
    pub unwind: u32,
}

/// One `RUNTIME_FUNCTION` record from the exception directory (v0.5 M22X).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeFunction {
    /// Start RVA of the function.
    pub begin: u32,
    /// End RVA (exclusive) of the function.
    pub end: u32,
    /// RVA of the function's `UNWIND_INFO`.
    pub unwind: u32,
    /// Validated unwind information.
    pub info: UnwindInfo,
}

/// Read-only view of a PE32+ DLL image (v0.5 M22N).
#[derive(Debug, Clone)]
pub struct PeImage {
    image_base: u64,
    dll_name: Option<String>,
    sections: Vec<PeSection>,
    /// Exports sorted by name; duplicate names keep the first entry.
    exports: Vec<PeExport>,
    /// Validated `RUNTIME_FUNCTION` entries (empty without `.pdata`).
    unwind: Vec<RuntimeFunction>,
}

impl PeImage {
    /// Preferred image load address.
    pub fn image_base(&self) -> u64 {
        self.image_base
    }

    /// Name recorded in the export directory, if any.
    pub fn dll_name(&self) -> Option<&str> {
        self.dll_name.as_deref()
    }

    /// Sections in section-table order.
    pub fn sections(&self) -> &[PeSection] {
        &self.sections
    }

    /// Exports sorted by name.
    pub fn exports(&self) -> &[PeExport] {
        &self.exports
    }

    /// Validated structured-exception entries (v0.5 M22X), in `.pdata` order.
    pub fn unwind(&self) -> &[RuntimeFunction] {
        &self.unwind
    }

    /// Look up a section by name.
    pub fn section(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// Look up an export by name.
    pub fn export(&self, name: &str) -> Option<&PeExport> {
        self.exports.iter().find(|export| export.name == name)
    }
}

/// Read a PE32+ DLL's sections, export directory and DLL name without loading
/// or executing the image.
pub fn read_dynamic(bytes: &[u8]) -> Result<PeImage, String> {
    read_pe(bytes, true)
}

/// Read a PE32+ image (executable or DLL) without loading or executing it
/// (v0.5 M22T). Export-directory data is optional for executables; DLL
/// consumers should keep using [`read_dynamic`] to retain its strict checks.
pub fn read_image(bytes: &[u8]) -> Result<PeImage, String> {
    read_pe(bytes, false)
}

fn read_pe(bytes: &[u8], require_dll: bool) -> Result<PeImage, String> {
    if bytes.len() < 0x40 {
        return Err("truncated PE header".to_string());
    }
    if &bytes[0..2] != b"MZ" {
        return Err("not a PE file".to_string());
    }
    let pe_offset = read_u32(bytes, 0x3c)? as usize;
    let signature_end = pe_offset
        .checked_add(4)
        .ok_or_else(|| "truncated PE header".to_string())?;
    if signature_end > bytes.len() {
        return Err("truncated PE header".to_string());
    }
    if &bytes[pe_offset..signature_end] != b"PE\0\0" {
        return Err("not a PE file".to_string());
    }
    let machine = read_u16(bytes, pe_offset + 4)?;
    if machine != super::COFF_MACHINE_X64 {
        return Err(format!("unsupported PE machine 0x{machine:04x}"));
    }
    let section_count = read_u16(bytes, pe_offset + 6)? as usize;
    let symbol_table_pointer = read_u32(bytes, pe_offset + 12)? as usize;
    let symbol_count = read_u32(bytes, pe_offset + 16)? as usize;
    let optional_size = read_u16(bytes, pe_offset + 20)? as usize;
    let characteristics = read_u16(bytes, pe_offset + 22)?;
    if require_dll && characteristics & IMAGE_FILE_DLL == 0 {
        return Err("expected a PE DLL (IMAGE_FILE_DLL), found an executable image".to_string());
    }

    let optional = pe_offset + 24;
    let optional_end = optional
        .checked_add(optional_size)
        .ok_or_else(|| "truncated PE optional header".to_string())?;
    if optional_size < DATA_DIRECTORY_OFFSET + DATA_DIRECTORY_SIZE || optional_end > bytes.len() {
        return Err("truncated PE optional header".to_string());
    }
    let magic = read_u16(bytes, optional)?;
    if magic != PE32_PLUS_MAGIC {
        return Err(format!(
            "unsupported PE optional header magic 0x{magic:04x}"
        ));
    }
    let image_base = read_u64(bytes, optional + 24)?;
    let directory_count = read_u32(bytes, optional + 108)? as usize;
    if directory_count <= EXPORT_DIRECTORY_INDEX {
        return Err("PE image has no data directories".to_string());
    }
    let export_entry =
        optional + DATA_DIRECTORY_OFFSET + EXPORT_DIRECTORY_INDEX * DATA_DIRECTORY_SIZE;
    if export_entry + DATA_DIRECTORY_SIZE > optional_end {
        return Err("truncated PE data directory".to_string());
    }
    let export_rva = read_u32(bytes, export_entry)?;
    let export_size = read_u32(bytes, export_entry + 4)?;
    if (export_rva == 0 || export_size == 0) && require_dll {
        return Err("PE image has no export directory".to_string());
    }
    let has_exports = export_rva != 0 && export_size != 0;

    let section_table = optional_end;
    let section_table_end = section_table
        .checked_add(
            section_count
                .checked_mul(40)
                .ok_or_else(|| "PE section table overflow".to_string())?,
        )
        .ok_or_else(|| "PE section table overflow".to_string())?;
    if section_table_end > bytes.len() {
        return Err("truncated PE section table".to_string());
    }

    // COFF string table for `/offset` long section names (v0.5 M22T). It
    // follows the symbol table; images written by `tess-link` set
    // `PointerToSymbolTable` to its start with `NumberOfSymbols = 0`.
    let string_table = if symbol_table_pointer != 0 {
        let offset = symbol_table_pointer
            .checked_add(symbol_count.saturating_mul(18))
            .ok_or_else(|| "COFF string table overflow".to_string())?;
        bytes.get(offset..).and_then(|tail| {
            if tail.len() < 4 {
                return None;
            }
            let size = read_u32(tail, 0).ok()? as usize;
            if size < 4 || size > tail.len() {
                return None;
            }
            Some(&tail[..size])
        })
    } else {
        None
    };

    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = section_table + index * 40;
        let name = section_name(&bytes[base..base + 8], string_table);
        let virtual_size = read_u32(bytes, base + 8)?;
        let virtual_address = read_u32(bytes, base + 12)?;
        let raw_size = read_u32(bytes, base + 16)?;
        let raw_offset = read_u32(bytes, base + 20)?;
        let characteristics = read_u32(bytes, base + 36)?;
        let data = if raw_size == 0 {
            Vec::new()
        } else {
            let end = (raw_offset as usize)
                .checked_add(raw_size as usize)
                .ok_or_else(|| format!("truncated PE section `{name}`"))?;
            bytes
                .get(raw_offset as usize..end)
                .ok_or_else(|| format!("truncated PE section `{name}`"))?
                .to_vec()
        };
        sections.push(PeSection {
            name,
            virtual_address,
            virtual_size,
            raw_size,
            raw_offset,
            characteristics,
            data,
        });
    }

    let unwind = read_unwind(bytes, &sections, optional, optional_end, directory_count)?;

    let mut exports: Vec<PeExport> = Vec::new();
    let mut dll_name = None;
    if has_exports {
        let directory = rva_slice(bytes, &sections, export_rva, EXPORT_DIRECTORY_SIZE)?;
        let name_rva = read_u32(directory, 12)?;
        let base = read_u32(directory, 16)?;
        let function_count = read_u32(directory, 20)? as usize;
        let name_count = read_u32(directory, 24)? as usize;
        let eat_rva = read_u32(directory, 28)?;
        let names_rva = read_u32(directory, 32)?;
        let ordinals_rva = read_u32(directory, 36)?;
        if function_count == 0 || name_count == 0 {
            if require_dll {
                return Err("PE export directory has no named exports".to_string());
            }
        } else {
            let eat = rva_slice(bytes, &sections, eat_rva, function_count * 4)?;
            let names = rva_slice(bytes, &sections, names_rva, name_count * 4)?;
            let ordinals = rva_slice(bytes, &sections, ordinals_rva, name_count * 2)?;

            exports.reserve(name_count);
            let mut seen = std::collections::BTreeSet::new();
            for index in 0..name_count {
                let name_rva = read_u32(names, index * 4)?;
                let ordinal_index = read_u16(ordinals, index * 2)? as usize;
                if ordinal_index >= function_count {
                    return Err(format!("PE export ordinal {ordinal_index} is out of range"));
                }
                let name = rva_cstr(bytes, &sections, name_rva)?;
                if name.is_empty() || !seen.insert(name.clone()) {
                    continue;
                }
                let rva = read_u32(eat, ordinal_index * 4)?;
                let function = rva != 0 && executable_rva(&sections, rva);
                exports.push(PeExport {
                    name,
                    rva,
                    ordinal: base.wrapping_add(ordinal_index as u32),
                    function,
                });
            }
            exports.sort_by(|left, right| {
                left.name
                    .cmp(&right.name)
                    .then_with(|| left.rva.cmp(&right.rva))
            });

            dll_name = if name_rva == 0 {
                None
            } else {
                Some(rva_cstr(bytes, &sections, name_rva)?)
            };
        }
    }

    Ok(PeImage {
        image_base,
        dll_name,
        sections,
        exports,
        unwind,
    })
}

/// Parse and validate the structured-exception tables (v0.5 M22X).
///
/// Returns the `RUNTIME_FUNCTION` entries in `.pdata` order. A missing
/// exception directory is accepted only when `.pdata` is absent or empty;
/// every other inconsistency fails closed with an `invalid PE unwind table`
/// message so `abi verify --library` (and any other reader) rejects a
/// malformed Windows ABI.
fn read_unwind(
    bytes: &[u8],
    sections: &[PeSection],
    optional: usize,
    optional_end: usize,
    directory_count: usize,
) -> Result<Vec<RuntimeFunction>, String> {
    if directory_count <= EXCEPTION_DIRECTORY_INDEX {
        return accept_absent_unwind(sections);
    }
    let entry = optional + DATA_DIRECTORY_OFFSET + EXCEPTION_DIRECTORY_INDEX * DATA_DIRECTORY_SIZE;
    if entry + DATA_DIRECTORY_SIZE > optional_end {
        return Err("truncated PE data directory".to_string());
    }
    let rva = read_u32(bytes, entry)?;
    let size = read_u32(bytes, entry + 4)?;
    if rva == 0 || size == 0 {
        return accept_absent_unwind(sections);
    }
    if size as usize % RUNTIME_FUNCTION_SIZE != 0 {
        return Err(format!(
            "invalid PE unwind table: exception directory size {size} is not a multiple of 12"
        ));
    }
    let table = rva_slice(bytes, sections, rva, size as usize)?;
    let mut functions = Vec::with_capacity(size as usize / RUNTIME_FUNCTION_SIZE);
    let mut previous_end: Option<u32> = None;
    for index in 0..(size as usize / RUNTIME_FUNCTION_SIZE) {
        let base = index * RUNTIME_FUNCTION_SIZE;
        let begin = read_u32(table, base)?;
        let end = read_u32(table, base + 4)?;
        let unwind_rva = read_u32(table, base + 8)?;
        if begin == 0 || end == 0 || begin >= end {
            return Err(format!(
                "invalid PE unwind table: function range 0x{begin:x}..0x{end:x} is invalid"
            ));
        }
        if !executable_rva(sections, begin) || !executable_rva(sections, end - 1) {
            return Err(format!(
                "invalid PE unwind table: function range 0x{begin:x}..0x{end:x} is not executable"
            ));
        }
        if let Some(previous) = previous_end {
            if begin < previous {
                return Err(format!(
                    "invalid PE unwind table: runtime functions are not sorted at 0x{begin:x}"
                ));
            }
        }
        previous_end = Some(end);
        let info = parse_unwind_info(bytes, sections, unwind_rva, 0)?;
        functions.push(RuntimeFunction {
            begin,
            end,
            unwind: unwind_rva,
            info,
        });
    }
    Ok(functions)
}

/// An image without an exception directory is valid only when `.pdata` is
/// absent or empty (leaf-only images carry no unwind records).
fn accept_absent_unwind(sections: &[PeSection]) -> Result<Vec<RuntimeFunction>, String> {
    if let Some(pdata) = sections.iter().find(|section| section.name == ".pdata") {
        if !pdata.data.is_empty() {
            return Err(
                "invalid PE unwind table: .pdata is present but the exception directory is empty"
                    .to_string(),
            );
        }
    }
    Ok(Vec::new())
}

/// Validate one `UNWIND_INFO` record and its `UNWIND_CODE` slots.
fn parse_unwind_info(
    bytes: &[u8],
    sections: &[PeSection],
    rva: u32,
    depth: usize,
) -> Result<UnwindInfo, String> {
    if depth > UNWIND_CHAIN_LIMIT {
        return Err(format!(
            "invalid PE unwind table: chained unwind depth exceeds {UNWIND_CHAIN_LIMIT}"
        ));
    }
    let header = rva_slice(bytes, sections, rva, UNWIND_INFO_HEADER_SIZE)?;
    let version = header[0] & UNWIND_VERSION_MASK;
    let flags = header[0] >> 3;
    let prolog_size = header[1];
    let count = header[2] as usize;
    let frame_register = header[3] & 0x0f;
    let frame_offset = header[3] >> 4;
    if version == 0 || version > 2 {
        return Err(format!(
            "invalid PE unwind table: unsupported UNWIND_INFO version {version}"
        ));
    }
    if flags & !0x07 != 0 {
        return Err(format!(
            "invalid PE unwind table: unknown UNWIND_INFO flags 0x{flags:02x}"
        ));
    }
    if count > 15 {
        return Err(format!(
            "invalid PE unwind table: CountOfCodes {count} exceeds 15"
        ));
    }
    if frame_register == 0 && frame_offset != 0 {
        return Err(
            "invalid PE unwind table: frame offset is set without a frame register".to_string(),
        );
    }
    let slots_at = rva
        .checked_add(UNWIND_INFO_HEADER_SIZE as u32)
        .ok_or_else(|| "invalid PE unwind table: unwind RVA overflow".to_string())?;
    let slots: &[u8] = if count == 0 {
        &[]
    } else {
        rva_slice(bytes, sections, slots_at, count * 2)?
    };
    let mut codes = Vec::new();
    let mut slot = 0usize;
    let mut previous_offset: Option<u8> = None;
    while slot < count {
        let offset = slots[slot * 2];
        let raw = slots[slot * 2 + 1];
        let op = raw & 0x0f;
        let info = raw >> 4;
        let extra_slots = match op {
            // UWOP_PUSH_NONVOL / UWOP_ALLOC_SMALL / UWOP_SET_FPREG.
            0 | 2 | 3 => 0,
            // UWOP_ALLOC_LARGE: 0 carries a u16 size, 1 a u32 size.
            1 => {
                if info > 1 {
                    return Err(format!(
                        "invalid PE unwind table: UWOP_ALLOC_LARGE info {info} is invalid"
                    ));
                }
                if info == 0 {
                    1
                } else {
                    2
                }
            }
            // UWOP_SAVE_NONVOL / UWOP_SAVE_XMM128 carry a u16 offset.
            4 | 8 => 1,
            // UWOP_SAVE_NONVOL_FAR / UWOP_SAVE_XMM128_FAR carry a u32 offset.
            5 | 9 => 2,
            // UWOP_PUSH_MACHFRAME.
            10 => {
                if info > 1 {
                    return Err(format!(
                        "invalid PE unwind table: UWOP_PUSH_MACHFRAME info {info} is invalid"
                    ));
                }
                0
            }
            6 | 7 => {
                return Err(format!(
                    "invalid PE unwind table: reserved unwind operation {op}"
                ));
            }
            _ => {
                return Err(format!(
                    "invalid PE unwind table: unknown unwind operation {op}"
                ));
            }
        };
        if op == 3 && frame_register == 0 {
            return Err(
                "invalid PE unwind table: UWOP_SET_FPREG without a frame register".to_string(),
            );
        }
        if offset > prolog_size {
            return Err(format!(
                "invalid PE unwind table: code offset {offset} exceeds prologue size {prolog_size}"
            ));
        }
        if let Some(previous) = previous_offset {
            if offset > previous {
                return Err(format!(
                    "invalid PE unwind table: unwind codes are not sorted at offset {offset}"
                ));
            }
        }
        previous_offset = Some(offset);
        if slot + 1 + extra_slots > count {
            return Err(
                "invalid PE unwind table: CountOfCodes is smaller than the encoded slots"
                    .to_string(),
            );
        }
        let extra = match op {
            1 if info == 0 => Some(read_u16(slots, (slot + 1) * 2)? as u32),
            1 => Some(read_u32(slots, (slot + 1) * 2)?),
            4 | 8 => Some(read_u16(slots, (slot + 1) * 2)? as u32),
            5 | 9 => Some(read_u32(slots, (slot + 1) * 2)?),
            _ => None,
        };
        codes.push(UnwindCode {
            offset,
            op,
            info,
            extra,
        });
        slot += 1 + extra_slots;
    }

    let chained = if flags & UNW_FLAG_CHAININFO != 0 {
        let codes_end = UNWIND_INFO_HEADER_SIZE + count * 2;
        let chain_offset = (codes_end + 3) & !3;
        let chain_at = rva
            .checked_add(chain_offset as u32)
            .ok_or_else(|| "invalid PE unwind table: chained unwind RVA overflow".to_string())?;
        let record = rva_slice(bytes, sections, chain_at, RUNTIME_FUNCTION_SIZE)?;
        let begin = read_u32(record, 0)?;
        let end = read_u32(record, 4)?;
        let unwind = read_u32(record, 8)?;
        if begin == 0 || end == 0 || begin >= end {
            return Err(format!(
                "invalid PE unwind table: chained range 0x{begin:x}..0x{end:x} is invalid"
            ));
        }
        if !executable_rva(sections, begin) || !executable_rva(sections, end - 1) {
            return Err(format!(
                "invalid PE unwind table: chained range 0x{begin:x}..0x{end:x} is not executable"
            ));
        }
        if unwind == rva {
            return Err(
                "invalid PE unwind table: chained unwind entry references itself".to_string(),
            );
        }
        // Validate the primary entry (and its own chain, if any).
        parse_unwind_info(bytes, sections, unwind, depth + 1)?;
        Some(ChainedFunction { begin, end, unwind })
    } else {
        None
    };

    Ok(UnwindInfo {
        version,
        flags,
        prolog_size,
        code_slots: header[2],
        frame_register,
        frame_offset,
        codes,
        chained,
    })
}

fn section_name(raw: &[u8], string_table: Option<&[u8]>) -> String {
    let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
    let name = String::from_utf8_lossy(&raw[..end]).into_owned();
    if let Some(offset) = name
        .strip_prefix('/')
        .and_then(|digits| digits.parse::<usize>().ok())
    {
        if let Some(table) = string_table {
            if offset < table.len() {
                return cstr_at(table, offset);
            }
        }
    }
    name
}

fn rva_to_offset(sections: &[PeSection], rva: u32) -> Option<usize> {
    let section = sections.iter().find(|section| section.contains_rva(rva))?;
    let delta = rva - section.virtual_address;
    if delta >= section.raw_size {
        return None;
    }
    Some(section.raw_offset as usize + delta as usize)
}

fn rva_slice<'a>(
    bytes: &'a [u8],
    sections: &[PeSection],
    rva: u32,
    len: usize,
) -> Result<&'a [u8], String> {
    let offset =
        rva_to_offset(sections, rva).ok_or_else(|| format!("invalid PE RVA 0x{rva:08x}"))?;
    bytes
        .get(offset..offset + len)
        .ok_or_else(|| format!("truncated PE data at RVA 0x{rva:08x}"))
}

fn rva_cstr(bytes: &[u8], sections: &[PeSection], rva: u32) -> Result<String, String> {
    let offset =
        rva_to_offset(sections, rva).ok_or_else(|| format!("invalid PE RVA 0x{rva:08x}"))?;
    if offset >= bytes.len() {
        return Err(format!("truncated PE string at RVA 0x{rva:08x}"));
    }
    Ok(cstr_at(bytes, offset))
}

fn executable_rva(sections: &[PeSection], rva: u32) -> bool {
    sections
        .iter()
        .find(|section| section.contains_rva(rva))
        .map(PeSection::executable)
        .unwrap_or(false)
}
