//! Object-file model and ELF64 / COFF x64 writers and readers (v0.5 M20).
//!
//! Both formats share one intermediate representation: an [`ObjectFile`] holds
//! ordered sections, a symbol list and per-section relocations. The assembler
//! produces this representation; the writers encode it deterministically. The
//! readers exist for `tess-objdump` and for tests that use the system linker as
//! an oracle.

pub mod archive;
pub mod coff;
pub mod elf;
pub mod pe;

/// Object container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFormat {
    /// ELF64 relocatable (`ET_REL`), Linux x86-64.
    Elf64,
    /// COFF x64 relocatable, Windows x64.
    CoffX64,
}

impl ObjectFormat {
    /// Format used for the current host.
    pub fn host() -> Self {
        if cfg!(windows) {
            ObjectFormat::CoffX64
        } else {
            ObjectFormat::Elf64
        }
    }

    /// File extension without the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            ObjectFormat::Elf64 => "o",
            ObjectFormat::CoffX64 => "obj",
        }
    }

    /// Human readable name used by `tess-objdump`.
    pub fn name(self) -> &'static str {
        match self {
            ObjectFormat::Elf64 => "elf64-x86-64",
            ObjectFormat::CoffX64 => "coff-x86-64",
        }
    }
}

/// Logical section kind; determines ordering, flags and unwinding support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Text,
    Data,
    Rodata,
    Bss,
    Pdata,
    Xdata,
    /// `.eh_frame` unwind information (v0.5 M22E).
    EhFrame,
    NoteGnuStack,
    Debug,
    /// PE resource section `.rsrc` (v0.5 M22L).
    Resource,
}

impl SectionKind {
    /// Canonical order used by both writers; never depends on hash order.
    pub fn order(self) -> u8 {
        match self {
            SectionKind::Text => 0,
            SectionKind::Rodata => 1,
            SectionKind::Data => 2,
            SectionKind::Bss => 3,
            SectionKind::Pdata => 4,
            SectionKind::Xdata => 5,
            SectionKind::EhFrame => 6,
            SectionKind::Debug => 7,
            SectionKind::NoteGnuStack => 8,
            SectionKind::Resource => 9,
        }
    }
}

/// One section of an object file.
#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub kind: SectionKind,
    pub align: u64,
    pub data: Vec<u8>,
    pub relocs: Vec<Relocation>,
}

/// Symbol binding/definition.
#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    /// `None` means undefined (external import).
    pub section: Option<usize>,
    pub value: u64,
    pub size: u64,
    pub global: bool,
    pub function: bool,
    /// Bytes of the prologue, used for COFF unwind information.
    pub prologue_size: u32,
    /// `sub rsp, N` amount, used for COFF unwind information.
    pub stack_size: u32,
}

impl Symbol {
    pub fn undefined(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            section: None,
            value: 0,
            size: 0,
            global: true,
            function: false,
            prologue_size: 0,
            stack_size: 0,
        }
    }
}

/// Relocation kinds shared by ELF and COFF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocKind {
    /// PC-relative 32-bit displacement (`R_X86_64_PC32` / `REL32`).
    Pc32,
    /// PC-relative call through PLT (`R_X86_64_PLT32` / `REL32`).
    Plt32,
    /// Absolute 64-bit (`R_X86_64_64` / `ADDR64`).
    Abs64,
    /// Absolute 32-bit (`R_X86_64_32` / `ADDR32`).
    Abs32,
    /// Absolute 32-bit without image base (`ADDR32NB`); COFF only in practice.
    Abs32Nb,
    /// Section-relative 32-bit (`IMAGE_REL_AMD64_SECREL`).
    SecRel,
}

/// One relocation applied at `offset` bytes into its section.
#[derive(Debug, Clone)]
pub struct Relocation {
    pub offset: u64,
    pub symbol: String,
    pub kind: RelocKind,
    pub addend: i64,
}

/// A complete relocatable object.
#[derive(Debug, Clone)]
pub struct ObjectFile {
    pub format: ObjectFormat,
    pub sections: Vec<Section>,
    pub symbols: Vec<Symbol>,
}

impl ObjectFile {
    pub fn new(format: ObjectFormat) -> Self {
        Self {
            format,
            sections: Vec::new(),
            symbols: Vec::new(),
        }
    }

    /// Add a section, returning its index. Sections with the same name reuse
    /// the existing index (the assembler may switch back and forth).
    pub fn section_index(&mut self, name: &str, kind: SectionKind) -> usize {
        if let Some(index) = self
            .sections
            .iter()
            .position(|section| section.name == name)
        {
            return index;
        }
        self.sections.push(Section {
            name: name.to_string(),
            kind,
            align: 1,
            data: Vec::new(),
            relocs: Vec::new(),
        });
        self.sections.len() - 1
    }

    /// Sections in canonical writer order.
    pub fn ordered_sections(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.sections.len()).collect();
        indices.sort_by(|left, right| {
            self.sections[*left]
                .kind
                .order()
                .cmp(&self.sections[*right].kind.order())
                .then_with(|| self.sections[*left].name.cmp(&self.sections[*right].name))
        });
        indices
    }

    /// Symbols ordered deterministically: locals by name, then globals by name.
    pub fn ordered_symbols(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.symbols.len()).collect();
        indices.sort_by(|left, right| {
            let left_symbol = &self.symbols[*left];
            let right_symbol = &self.symbols[*right];
            left_symbol
                .global
                .cmp(&right_symbol.global)
                .then_with(|| left_symbol.name.cmp(&right_symbol.name))
        });
        indices
    }

    /// Find a symbol by name.
    pub fn symbol(&self, name: &str) -> Option<&Symbol> {
        self.symbols.iter().find(|symbol| symbol.name == name)
    }

    /// Encode the object to bytes.
    pub fn write(&self) -> Result<Vec<u8>, String> {
        match self.format {
            ObjectFormat::Elf64 => elf::write(self),
            ObjectFormat::CoffX64 => coff::write(self),
        }
    }

    /// Parse an object file, detecting ELF64 or COFF x64 by magic/header.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() >= 4 && bytes[..4] == [0x7f, b'E', b'L', b'F'] {
            return elf::read(bytes);
        }
        if bytes.len() >= 2 && u16::from_le_bytes([bytes[0], bytes[1]]) == COFF_MACHINE_X64 {
            return coff::read(bytes);
        }
        Err("unrecognized object file format".to_string())
    }
}

/// COFF machine identifier for x86-64.
pub const COFF_MACHINE_X64: u16 = 0x8664;

// ---------------------------------------------------------------------------
// Shared encoding helpers
// ---------------------------------------------------------------------------

pub(crate) fn write_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("truncated object at {offset}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

pub(crate) fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("truncated object at {offset}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub(crate) fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, String> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| format!("truncated object at {offset}"))?;
    let mut array = [0u8; 8];
    array.copy_from_slice(slice);
    Ok(u64::from_le_bytes(array))
}

pub(crate) fn cstr_at(bytes: &[u8], offset: usize) -> String {
    let end = bytes[offset..]
        .iter()
        .position(|byte| *byte == 0)
        .map(|length| offset + length)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[offset..end]).into_owned()
}

/// Escape a symbol name for stable text output.
pub fn printable_symbol(name: &str) -> String {
    name.to_string()
}
