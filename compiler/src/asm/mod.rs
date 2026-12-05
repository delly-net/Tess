//! Self-hosted assembler for the AT&T subset emitted by the MIR backend
//! (v0.5 M20).
//!
//! The emitter in [`crate::backend::x86_64`] writes GNU `as`-compatible text.
//! This module parses that text directly, encodes x86-64 machine code and
//! produces the shared [`ObjectFile`] model, which is then written as ELF64 or
//! COFF x64. No external assembler is involved on this path.
//!
//! The supported subset is exactly what the backend emits: moves, integer ALU,
//! shifts, comparisons, setcc/jcc, calls, stack frame instructions, a small
//! SSE2 set, and the directives `.text`, `.data`, `.section`, `.globl`,
//! `.type`, `.p2align`, `.byte` and `.quad`.
//!
//! Branch targets are always encoded as 32-bit displacements (no short-jump
//! relaxation); local targets in the same section are resolved directly, other
//! targets become relocations.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::obj::{ObjectFile, ObjectFormat, RelocKind, Relocation, SectionKind, Symbol};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Assemble a complete assembly unit into an object file.
pub fn assemble(source: &str, format: ObjectFormat) -> Result<ObjectFile, String> {
    Ok(assemble_with_debug(source, format)?.0)
}

/// One `.loc` marker, resolved to a section-relative offset (v0.5 M22E).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DebugLineEntry {
    pub section: usize,
    pub offset: u64,
    pub line: u32,
    pub column: u32,
}

/// One source-level variable recorded by a `.tessdbgvar` directive
/// (v0.5 M22V).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugVariable {
    /// Sanitized function symbol the variable belongs to.
    pub function: String,
    /// `true` for `DW_TAG_formal_parameter`, `false` for `DW_TAG_variable`.
    pub parameter: bool,
    /// Source binding name.
    pub name: String,
    /// Positive frame offset below `rbp` (`DW_OP_fbreg -offset`).
    pub offset: i64,
    /// Size in bytes of the slot representation.
    pub size: u64,
    /// DWARF base type encoding (`DW_ATE_*`); `DW_ATE_address` (1) marks a
    /// pointer-like slot that gets a pointer type DIE instead of a base type.
    pub encoding: u8,
    /// Stable type label interned into `.debug_str`.
    pub type_label: String,
    /// Stack slot for source-level locals (v0.5 M22W); `None` for parameters.
    pub slot: Option<u32>,
}

/// One lexical scope boundary from `.tessdbgscope`, resolved to a
/// section-relative offset (v0.5 M22W).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugScopeMark {
    /// Sanitized function symbol the scope belongs to.
    pub function: String,
    /// Stack slot of the scoped local.
    pub slot: u32,
    /// `true` for the scope start marker, `false` for the end marker.
    pub start: bool,
    pub section: usize,
    pub offset: u64,
}

/// Source file and line markers collected while assembling.
#[derive(Debug, Clone, Default)]
pub struct DebugInfo {
    pub file: Option<String>,
    pub lines: Vec<DebugLineEntry>,
    /// Parameters and user locals from `.tessdbgvar` (v0.5 M22V).
    pub vars: Vec<DebugVariable>,
    /// Lexical scope boundaries from `.tessdbgscope` (v0.5 M22W).
    pub scopes: Vec<DebugScopeMark>,
}

/// Assemble and return the line-table markers emitted by `.file`/`.loc`.
pub fn assemble_with_debug(
    source: &str,
    format: ObjectFormat,
) -> Result<(ObjectFile, DebugInfo), String> {
    let mut parsed = parse(source, format)?;
    let labels = layout(&mut parsed)?;
    let object = encode_all(&parsed, labels)?;
    Ok((
        object,
        DebugInfo {
            file: parsed.debug_file.clone(),
            lines: parsed.debug_lines.clone(),
            vars: parsed.debug_vars.clone(),
            scopes: parsed.debug_scopes.clone(),
        },
    ))
}

// ---------------------------------------------------------------------------
// Parsed representation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reg {
    Gpr(u8, u8), // register number, width in bytes (8, 4, 2, 1)
    Xmm(u8),
}

#[derive(Debug, Clone)]
struct Mem {
    disp: i64,
    base: Option<u8>,
    index: Option<u8>,
    scale: u8,
    rip: Option<String>,
}

#[derive(Debug, Clone)]
enum Operand {
    Reg(Reg),
    Imm(i64),
    Mem(Mem),
    Label(String),
    Indirect(Reg),
}

#[derive(Debug, Clone)]
enum Quad {
    Int(u64),
    Symbol(String, i64),
}

#[derive(Debug, Clone)]
enum ItemKind {
    Label(String),
    Instr {
        mnemonic: String,
        operands: Vec<Operand>,
        line: usize,
    },
    Bytes(Vec<u8>),
    Quad(Quad),
    Align(u64),
    /// `.loc <file> <line> <column>` marker (v0.5 M22E).
    Loc {
        line: u32,
        column: u32,
    },
    /// `.tessdbgscope <function> <slot> <s|e>` marker (v0.5 M22W).
    DbgScope {
        function: String,
        slot: u32,
        start: bool,
    },
}

#[derive(Debug, Clone)]
struct Item {
    kind: ItemKind,
    section: usize,
}

#[derive(Debug)]
struct Parsed {
    object: ObjectFile,
    items: Vec<Item>,
    globals: BTreeSet<String>,
    functions: BTreeSet<String>,
    /// Label name -> (object section index, offset).
    labels: BTreeMap<String, (usize, u64)>,
    /// Source file from `.file 1 "..."` (v0.5 M22E).
    debug_file: Option<String>,
    /// Resolved `.loc` markers (v0.5 M22E).
    debug_lines: Vec<DebugLineEntry>,
    /// `.tessdbgvar` records (v0.5 M22V).
    debug_vars: Vec<DebugVariable>,
    /// Resolved `.tessdbgscope` markers (v0.5 M22W).
    debug_scopes: Vec<DebugScopeMark>,
}

fn parse(source: &str, format: ObjectFormat) -> Result<Parsed, String> {
    let mut object = ObjectFile::new(format);
    let mut items = Vec::new();
    let mut globals = BTreeSet::new();
    let mut functions = BTreeSet::new();
    let mut debug_file: Option<String> = None;
    let mut debug_vars: Vec<DebugVariable> = Vec::new();
    let mut section = object.section_index(".text", SectionKind::Text);

    for (line_index, raw) in source.lines().enumerate() {
        let line_number = line_index + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(label) = line.strip_suffix(':') {
            let label = label.trim();
            if label.is_empty() {
                return Err(format!("line {line_number}: empty label"));
            }
            items.push(Item {
                kind: ItemKind::Label(label.to_string()),
                section,
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix('.') {
            let (directive, rest) = split_once_whitespace(rest);
            match directive {
                "text" => {
                    section = object.section_index(".text", SectionKind::Text);
                }
                "data" => {
                    section = object.section_index(".data", SectionKind::Data);
                }
                "section" => {
                    let name = rest
                        .split(',')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"');
                    let kind = section_kind(name);
                    section = object.section_index(name, kind);
                }
                "globl" | "global" => {
                    globals.insert(rest.trim().to_string());
                }
                "type" => {
                    let name = rest.split(',').next().unwrap_or("").trim();
                    if rest.contains("@function") {
                        functions.insert(name.to_string());
                    }
                }
                "p2align" | "align" => {
                    let value: u32 = rest
                        .trim()
                        .parse()
                        .map_err(|_| format!("line {line_number}: bad alignment `{rest}`"))?;
                    let align = if directive == "p2align" {
                        1u64 << value
                    } else {
                        value.max(1) as u64
                    };
                    if align > 4096 {
                        return Err(format!(
                            "line {line_number}: alignment {align} is too large"
                        ));
                    }
                    let section_ref = &mut object.sections[section];
                    section_ref.align = section_ref.align.max(align);
                    items.push(Item {
                        kind: ItemKind::Align(align),
                        section,
                    });
                }
                "zero" => {
                    let count: usize = rest
                        .trim()
                        .parse()
                        .map_err(|_| format!("line {line_number}: bad .zero count `{rest}`"))?;
                    if count > 16 * 1024 * 1024 {
                        return Err(format!(
                            "line {line_number}: .zero count {count} is too large"
                        ));
                    }
                    items.push(Item {
                        kind: ItemKind::Bytes(vec![0; count]),
                        section,
                    });
                }
                "byte" => {
                    let mut bytes = Vec::new();
                    for token in rest.split(',') {
                        let token = token.trim();
                        if token.is_empty() {
                            continue;
                        }
                        let value = parse_integer(token)
                            .map_err(|_| format!("line {line_number}: bad byte `{token}`"))?;
                        bytes.push(value as u8);
                    }
                    items.push(Item {
                        kind: ItemKind::Bytes(bytes),
                        section,
                    });
                }
                "quad" => {
                    let token = rest.trim();
                    let quad = if let Ok(value) = parse_integer(token) {
                        Quad::Int(value as u64)
                    } else {
                        let (symbol, addend) = parse_symbol_reference(token)
                            .map_err(|_| format!("line {line_number}: bad quad `{token}`"))?;
                        Quad::Symbol(symbol, addend)
                    };
                    items.push(Item {
                        kind: ItemKind::Quad(quad),
                        section,
                    });
                }
                "file" => {
                    // `.file <index> "path"`; only one source file is emitted.
                    if let Some(start) = rest.find('"') {
                        let after = &rest[start + 1..];
                        if let Some(end) = after.find('"') {
                            debug_file = Some(after[..end].replace("\\\"", "\""));
                        }
                    }
                }
                "loc" => {
                    // `.loc <file> <line> <column>`
                    let mut parts = rest.split_whitespace();
                    let _file = parts.next();
                    let line: u32 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("line {line_number}: bad .loc line"))?;
                    let column: u32 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0);
                    items.push(Item {
                        kind: ItemKind::Loc { line, column },
                        section,
                    });
                }
                "tessdbgvar" => {
                    // `.tessdbgvar <function> <p|v> <offset> <size> <encoding>
                    //               <type_label> <name>` (v0.5 M22V).
                    let mut parts = rest.split_whitespace();
                    let function = parts
                        .next()
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar"))?;
                    let kind = parts
                        .next()
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar"))?;
                    let parameter = match kind {
                        "p" => true,
                        "v" => false,
                        other => {
                            return Err(format!(
                                "line {line_number}: bad .tessdbgvar kind `{other}`"
                            ))
                        }
                    };
                    let offset: i64 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar offset"))?;
                    let size: u64 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar size"))?;
                    let encoding: u8 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar encoding"))?;
                    let type_label = parts
                        .next()
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar type"))?;
                    let name = parts
                        .next()
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgvar name"))?;
                    // Optional trailing slot for source-level locals (M22W).
                    let slot = match parts.next() {
                        Some(value) => Some(value.parse().map_err(|_| {
                            format!("line {line_number}: bad .tessdbgvar slot")
                        })?),
                        None => None,
                    };
                    if parts.next().is_some() {
                        return Err(format!("line {line_number}: too many .tessdbgvar operands"));
                    }
                    debug_vars.push(DebugVariable {
                        function: function.to_string(),
                        parameter,
                        name: name.to_string(),
                        offset,
                        size,
                        encoding,
                        type_label: type_label.to_string(),
                        slot: if parameter { None } else { slot },
                    });
                }
                "tessdbgscope" => {
                    // `.tessdbgscope <function> <slot> <s|e>` (v0.5 M22W).
                    // Resolved to a section offset in the layout pass.
                    let mut parts = rest.split_whitespace();
                    let function = parts
                        .next()
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgscope"))?;
                    let slot: u32 = parts
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("line {line_number}: bad .tessdbgscope slot"))?;
                    let start = match parts.next() {
                        Some("s") => true,
                        Some("e") => false,
                        _ => return Err(format!("line {line_number}: bad .tessdbgscope kind")),
                    };
                    if parts.next().is_some() {
                        return Err(format!("line {line_number}: too many .tessdbgscope operands"));
                    }
                    items.push(Item {
                        kind: ItemKind::DbgScope {
                            function: function.to_string(),
                            slot,
                            start,
                        },
                        section,
                    });
                }
                "size" | "ident" | "local" | "weak" | "hidden" => {}
                other => {
                    return Err(format!(
                        "line {line_number}: unsupported directive `.{other}`"
                    ));
                }
            }
            continue;
        }

        let (mnemonic, rest) = split_once_whitespace(line);
        if mnemonic.is_empty() {
            continue;
        }
        // `rep movsb` / `rep stosb` are written as two tokens but encode as a
        // single prefixed instruction; normalise them before operand parsing.
        let (mnemonic, rest) = match (mnemonic, rest.trim()) {
            ("rep", "movsb") => ("rep_movsb", ""),
            ("rep", "stosb") => ("rep_stosb", ""),
            _ => (mnemonic, rest),
        };
        let operands = parse_operands(rest, line_number)?;
        items.push(Item {
            kind: ItemKind::Instr {
                mnemonic: mnemonic.to_string(),
                operands,
                line: line_number,
            },
            section,
        });
    }

    Ok(Parsed {
        object,
        items,
        globals,
        functions,
        labels: BTreeMap::new(),
        debug_file,
        debug_lines: Vec::new(),
        debug_vars,
        debug_scopes: Vec::new(),
    })
}

fn section_kind(name: &str) -> SectionKind {
    match name {
        ".text" => SectionKind::Text,
        ".data" => SectionKind::Data,
        ".rodata" => SectionKind::Rodata,
        ".bss" => SectionKind::Bss,
        ".pdata" => SectionKind::Pdata,
        ".xdata" => SectionKind::Xdata,
        ".eh_frame" => SectionKind::EhFrame,
        ".note.GNU-stack" => SectionKind::NoteGnuStack,
        _ => SectionKind::Debug,
    }
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(index) => &line[..index],
        None => line,
    }
}

fn split_once_whitespace(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.find(|ch: char| ch.is_whitespace()) {
        Some(index) => (&text[..index], text[index..].trim()),
        None => (text, ""),
    }
}

fn parse_operands(text: &str, line: usize) -> Result<Vec<Operand>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                result.push(parse_operand(text[start..index].trim(), line)?);
                start = index + 1;
            }
            _ => {}
        }
    }
    result.push(parse_operand(text[start..].trim(), line)?);
    Ok(result)
}

fn parse_operand(text: &str, line: usize) -> Result<Operand, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("line {line}: empty operand"));
    }
    if let Some(register) = text.strip_prefix('*') {
        let register = parse_register(register.trim())
            .ok_or_else(|| format!("line {line}: bad indirect register `{text}`"))?;
        return Ok(Operand::Indirect(register));
    }
    if let Some(immediate) = text.strip_prefix('$') {
        let value =
            parse_integer(immediate).map_err(|_| format!("line {line}: bad immediate `{text}`"))?;
        return Ok(Operand::Imm(value));
    }
    if text.starts_with('%') {
        let register =
            parse_register(text).ok_or_else(|| format!("line {line}: bad register `{text}`"))?;
        return Ok(Operand::Reg(register));
    }
    if text.contains('(') {
        return Ok(Operand::Mem(parse_memory(text, line)?));
    }
    Ok(Operand::Label(text.to_string()))
}

fn parse_memory(text: &str, line: usize) -> Result<Mem, String> {
    let open = text
        .find('(')
        .ok_or_else(|| format!("line {line}: bad memory operand `{text}`"))?;
    let close = text
        .rfind(')')
        .ok_or_else(|| format!("line {line}: bad memory operand `{text}`"))?;
    if close < open {
        return Err(format!("line {line}: bad memory operand `{text}`"));
    }
    let disp_text = text[..open].trim();
    let inner = &text[open + 1..close];
    let mut parts = inner.split(',').map(str::trim);
    let base_text = parts.next().unwrap_or("");
    let index_text = parts.next().unwrap_or("");
    let scale_text = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return Err(format!("line {line}: bad memory operand `{text}`"));
    }

    let mut mem = Mem {
        disp: 0,
        base: None,
        index: None,
        scale: 1,
        rip: None,
    };
    if base_text == "%rip" {
        if disp_text.is_empty() {
            return Err(format!("line {line}: `(%rip)` requires a symbol"));
        }
        mem.rip = Some(disp_text.to_string());
        return Ok(mem);
    }
    if !disp_text.is_empty() {
        mem.disp = parse_integer(disp_text)
            .map_err(|_| format!("line {line}: bad displacement `{disp_text}`"))?;
    }
    if !base_text.is_empty() {
        let register = parse_register(base_text)
            .ok_or_else(|| format!("line {line}: bad base register `{base_text}`"))?;
        match register {
            Reg::Gpr(number, _) => mem.base = Some(number),
            Reg::Xmm(_) => return Err(format!("line {line}: xmm cannot be a base register")),
        }
    }
    if !index_text.is_empty() {
        let register = parse_register(index_text)
            .ok_or_else(|| format!("line {line}: bad index register `{index_text}`"))?;
        match register {
            Reg::Gpr(number, _) => mem.index = Some(number),
            Reg::Xmm(_) => return Err(format!("line {line}: xmm cannot be an index register")),
        }
    }
    if !scale_text.is_empty() {
        mem.scale = scale_text
            .parse()
            .map_err(|_| format!("line {line}: bad scale `{scale_text}`"))?;
        if !matches!(mem.scale, 1 | 2 | 4 | 8) {
            return Err(format!("line {line}: invalid scale {scale_text}"));
        }
    }
    Ok(mem)
}

fn parse_register(text: &str) -> Option<Reg> {
    let name = text.trim().trim_start_matches('%');
    let table8: &[(&str, u8)] = &[
        ("rax", 0),
        ("rcx", 1),
        ("rdx", 2),
        ("rbx", 3),
        ("rsp", 4),
        ("rbp", 5),
        ("rsi", 6),
        ("rdi", 7),
    ];
    for (candidate, number) in table8 {
        if name == *candidate {
            return Some(Reg::Gpr(*number, 8));
        }
    }
    let table32: &[(&str, u8)] = &[
        ("eax", 0),
        ("ecx", 1),
        ("edx", 2),
        ("ebx", 3),
        ("esp", 4),
        ("ebp", 5),
        ("esi", 6),
        ("edi", 7),
    ];
    for (candidate, number) in table32 {
        if name == *candidate {
            return Some(Reg::Gpr(*number, 4));
        }
    }
    let table16: &[(&str, u8)] = &[
        ("ax", 0),
        ("cx", 1),
        ("dx", 2),
        ("bx", 3),
        ("sp", 4),
        ("bp", 5),
        ("si", 6),
        ("di", 7),
    ];
    for (candidate, number) in table16 {
        if name == *candidate {
            return Some(Reg::Gpr(*number, 2));
        }
    }
    let table_byte: &[(&str, u8)] = &[
        ("al", 0),
        ("cl", 1),
        ("dl", 2),
        ("bl", 3),
        ("spl", 4),
        ("bpl", 5),
        ("sil", 6),
        ("dil", 7),
    ];
    for (candidate, number) in table_byte {
        if name == *candidate {
            return Some(Reg::Gpr(*number, 1));
        }
    }
    if let Some(rest) = name.strip_prefix("xmm") {
        if let Ok(number) = rest.parse::<u8>() {
            if number < 16 {
                return Some(Reg::Xmm(number));
            }
        }
    }
    // r8b..r15b, r8w..r15w, r8d..r15d, r8..r15.
    if let Some(rest) = name.strip_prefix('r') {
        let (number_text, width) = match rest.chars().last() {
            Some('b') => (&rest[..rest.len() - 1], 1u8),
            Some('w') => (&rest[..rest.len() - 1], 2u8),
            Some('d') => (&rest[..rest.len() - 1], 4u8),
            _ => (rest, 8u8),
        };
        if let Ok(number) = number_text.parse::<u8>() {
            if (8..=15).contains(&number) {
                return Some(Reg::Gpr(number, width));
            }
        }
    }
    None
}

fn parse_integer(text: &str) -> Result<i64, ()> {
    let text = text.trim();
    if let Some(value) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u64::from_str_radix(value, 16)
            .map(|value| value as i64)
            .map_err(|_| ());
    }
    text.parse::<i64>().map_err(|_| ())
}

fn parse_symbol_reference(text: &str) -> Result<(String, i64), ()> {
    let text = text.trim();
    if let Some(index) = text.find('+') {
        let symbol = text[..index].trim();
        let addend = text[index + 1..].trim().parse::<i64>().map_err(|_| ())?;
        if symbol.is_empty() {
            return Err(());
        }
        return Ok((symbol.to_string(), addend));
    }
    if let Some(index) = text.rfind('-') {
        if index > 0 {
            let symbol = text[..index].trim();
            let addend = text[index + 1..].trim().parse::<i64>().map_err(|_| ())?;
            if symbol.is_empty() {
                return Err(());
            }
            return Ok((symbol.to_string(), -addend));
        }
    }
    if text.is_empty() {
        return Err(());
    }
    Ok((text.to_string(), 0))
}

// ---------------------------------------------------------------------------
// Pass 1: layout
// ---------------------------------------------------------------------------

fn layout(parsed: &mut Parsed) -> Result<BTreeMap<String, (usize, u64)>, String> {
    let mut offsets = vec![0u64; parsed.object.sections.len()];
    let mut labels: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut debug_lines: Vec<DebugLineEntry> = Vec::new();
    let mut debug_scopes: Vec<DebugScopeMark> = Vec::new();
    let empty = BTreeMap::new();

    // Materialise section data buffers so `.byte` sizes are visible.
    for (index, item) in parsed.items.iter().enumerate() {
        let section = item.section;
        match &item.kind {
            ItemKind::Label(name) => {
                if labels
                    .insert(name.clone(), (section, offsets[section]))
                    .is_some()
                {
                    return Err(format!("duplicate label `{name}`"));
                }
            }
            ItemKind::Instr {
                mnemonic,
                operands,
                line,
            } => {
                let encoded =
                    encode_instruction(mnemonic, operands, &empty, section, offsets[section])
                        .map_err(|message| format!("line {line}: {message}"))?;
                offsets[section] += encoded.bytes.len() as u64;
            }
            ItemKind::Bytes(bytes) => offsets[section] += bytes.len() as u64,
            ItemKind::Quad(_) => offsets[section] += 8,
            ItemKind::Align(align) => {
                offsets[section] = (offsets[section] + align - 1) & !(align - 1);
            }
            ItemKind::Loc { line, column } => {
                debug_lines.push(DebugLineEntry {
                    section,
                    offset: offsets[section],
                    line: *line,
                    column: *column,
                });
            }
            ItemKind::DbgScope {
                function,
                slot,
                start,
            } => {
                debug_scopes.push(DebugScopeMark {
                    function: function.clone(),
                    slot: *slot,
                    start: *start,
                    section,
                    offset: offsets[section],
                });
            }
        }
        let _ = index;
    }
    for (index, section) in parsed.object.sections.iter_mut().enumerate() {
        section.data = vec![0u8; offsets[index] as usize];
    }
    parsed.labels = labels.clone();
    parsed.debug_lines = debug_lines;
    parsed.debug_scopes = debug_scopes;
    Ok(labels)
}

// ---------------------------------------------------------------------------
// Pass 2: encoding
// ---------------------------------------------------------------------------

fn encode_all(
    parsed: &Parsed,
    labels: BTreeMap<String, (usize, u64)>,
) -> Result<ObjectFile, String> {
    let mut object = parsed.object.clone();
    let mut offsets = vec![0u64; object.sections.len()];
    let mut referenced: BTreeSet<String> = BTreeSet::new();

    // Track the current function for unwind metadata.
    let function_names: BTreeSet<String> = parsed.functions.clone();
    let mut current_function: Option<String> = None;
    let mut function_meta: HashMap<String, (u32, u32)> = HashMap::new();

    for item in &parsed.items {
        let section = item.section;
        match &item.kind {
            ItemKind::Label(name) => {
                if function_names.contains(name) {
                    current_function = Some(name.clone());
                }
            }
            ItemKind::Instr {
                mnemonic,
                operands,
                line,
            } => {
                let encoded =
                    encode_instruction(mnemonic, operands, &labels, section, offsets[section])
                        .map_err(|message| format!("line {line}: {message}"))?;
                let start = offsets[section] as usize;
                let end = start + encoded.bytes.len();
                if object.sections[section].data.len() < end {
                    return Err("internal: section buffer too small".to_string());
                }
                object.sections[section].data[start..end].copy_from_slice(&encoded.bytes);
                for (offset, kind, symbol, addend) in encoded.relocs {
                    referenced.insert(symbol.clone());
                    object.sections[section].relocs.push(Relocation {
                        offset: start as u64 + offset as u64,
                        symbol,
                        kind,
                        addend,
                    });
                }
                if mnemonic == "subq" {
                    if let (Some(Operand::Imm(amount)), Some(Operand::Reg(Reg::Gpr(4, 8)))) =
                        (operands.first(), operands.get(1))
                    {
                        if *amount > 0 {
                            if let Some(function) = &current_function {
                                let entry = function_meta.entry(function.clone()).or_insert((0, 0));
                                if entry.1 == 0 {
                                    let label_offset = labels
                                        .get(function)
                                        .map(|(_, offset)| *offset)
                                        .unwrap_or(0);
                                    entry.0 = *amount as u32;
                                    entry.1 = (start as u64 + encoded.bytes.len() as u64
                                        - label_offset)
                                        as u32;
                                }
                            }
                        }
                    }
                }
                offsets[section] += encoded.bytes.len() as u64;
            }
            ItemKind::Bytes(bytes) => {
                let start = offsets[section] as usize;
                object.sections[section].data[start..start + bytes.len()].copy_from_slice(bytes);
                offsets[section] += bytes.len() as u64;
            }
            ItemKind::Quad(quad) => {
                let start = offsets[section] as usize;
                match quad {
                    Quad::Int(value) => {
                        object.sections[section].data[start..start + 8]
                            .copy_from_slice(&value.to_le_bytes());
                    }
                    Quad::Symbol(symbol, addend) => {
                        referenced.insert(symbol.clone());
                        object.sections[section].relocs.push(Relocation {
                            offset: start as u64,
                            symbol: symbol.clone(),
                            kind: RelocKind::Abs64,
                            addend: *addend,
                        });
                    }
                }
                offsets[section] += 8;
            }
            ItemKind::Align(align) => {
                let aligned = (offsets[section] + align - 1) & !(align - 1);
                offsets[section] = aligned;
            }
            ItemKind::Loc { .. } | ItemKind::DbgScope { .. } => {}
        }
    }

    // Symbols for defined labels.
    let mut symbols: Vec<Symbol> = Vec::new();
    for (name, (section, offset)) in &labels {
        symbols.push(Symbol {
            name: name.clone(),
            section: Some(*section),
            value: *offset,
            size: 0,
            global: parsed.globals.contains(name),
            function: function_names.contains(name),
            prologue_size: 0,
            stack_size: 0,
        });
    }
    // Function sizes: next function in the same section, else end of section.
    let mut function_positions: Vec<(usize, u64, usize)> = symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.function)
        .map(|(index, symbol)| (symbol.section.unwrap_or(0), symbol.value, index))
        .collect();
    function_positions.sort();
    for position in 0..function_positions.len() {
        let (section, value, index) = function_positions[position];
        let next = function_positions
            .get(position + 1)
            .filter(|(next_section, _, _)| *next_section == section)
            .map(|(_, next_value, _)| *next_value)
            .unwrap_or(object.sections[section].data.len() as u64);
        symbols[index].size = next.saturating_sub(value);
        if let Some((stack_size, prologue_size)) = function_meta.get(&symbols[index].name) {
            symbols[index].stack_size = *stack_size;
            symbols[index].prologue_size = *prologue_size;
        }
    }
    // Undefined symbols referenced by relocations.
    for name in referenced {
        if !labels.contains_key(&name) && !symbols.iter().any(|symbol| symbol.name == name) {
            symbols.push(Symbol::undefined(name));
        }
    }
    object.symbols = symbols;
    Ok(object)
}

// ---------------------------------------------------------------------------
// Instruction encoding
// ---------------------------------------------------------------------------

struct Encoded {
    bytes: Vec<u8>,
    /// (offset within instruction, kind, symbol, addend)
    relocs: Vec<(usize, RelocKind, String, i64)>,
}

impl Encoded {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            relocs: Vec::new(),
        }
    }
}

type Labels = BTreeMap<String, (usize, u64)>;

fn encode_instruction(
    mnemonic: &str,
    operands: &[Operand],
    labels: &Labels,
    section: usize,
    offset: u64,
) -> Result<Encoded, String> {
    let mut out = Encoded::new();
    match mnemonic {
        "movq" => encode_movq(&mut out, operands)?,
        "movl" => encode_movl(&mut out, operands)?,
        "movw" => encode_mov_width(&mut out, operands, 2)?,
        "movb" => encode_mov_width(&mut out, operands, 1)?,
        "movabsq" => encode_movabsq(&mut out, operands)?,
        "movsbq" | "movswq" | "movslq" | "movzbq" | "movzwq" | "movzbl" => {
            encode_mov_extend(&mut out, mnemonic, operands)?
        }
        "leaq" => encode_leaq(&mut out, operands, labels, section, offset)?,
        "pushq" | "popq" => encode_push_pop(&mut out, mnemonic, operands)?,
        "addq" | "subq" | "andq" | "orq" | "xorq" | "cmpq" | "testq" => {
            encode_alu(&mut out, mnemonic, operands, 8)?
        }
        "addl" | "subl" | "andl" | "orl" | "xorl" | "cmpl" | "testl" => {
            encode_alu(&mut out, mnemonic, operands, 4)?
        }
        "addb" | "subb" | "andb" | "orb" | "xorb" | "cmpb" => {
            encode_alu(&mut out, mnemonic, operands, 1)?
        }
        "imulq" => encode_imul(&mut out, operands)?,
        "mulq" | "divq" | "idivq" => encode_mul_div(&mut out, mnemonic, operands)?,
        "negq" | "notq" => encode_unary(&mut out, mnemonic, operands)?,
        "shlq" | "shrq" | "sarq" => encode_shift(&mut out, mnemonic, operands)?,
        "jmp" => encode_jump(&mut out, "jmp", operands, labels, section, offset)?,
        "je" | "jne" | "jl" | "jle" | "jg" | "jge" | "jb" | "jbe" | "ja" | "jae" | "jo" | "jno"
        | "jc" | "jnc" | "jp" | "jnp" | "js" | "jns" => {
            encode_jump(&mut out, mnemonic, operands, labels, section, offset)?
        }
        "call" => encode_call(&mut out, operands, labels, section, offset)?,
        "ret" => out.bytes.push(0xc3),
        "leave" => out.bytes.push(0xc9),
        "ud2" => out.bytes.extend_from_slice(&[0x0f, 0x0b]),
        "syscall" => out.bytes.extend_from_slice(&[0x0f, 0x05]),
        "cqto" => out.bytes.extend_from_slice(&[0x48, 0x99]),
        "rep_movsb" => out.bytes.extend_from_slice(&[0xf3, 0xa4]),
        "rep_stosb" => out.bytes.extend_from_slice(&[0xf3, 0xaa]),
        "std" => out.bytes.push(0xfd),
        "cld" => out.bytes.push(0xfc),
        mnemonic if mnemonic.starts_with("set") => encode_setcc(&mut out, mnemonic, operands)?,
        mnemonic if is_sse(mnemonic) => encode_sse(&mut out, mnemonic, operands)?,
        other => return Err(format!("unsupported instruction `{other}`")),
    }
    Ok(out)
}

fn is_sse(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "addsd"
            | "subsd"
            | "mulsd"
            | "divsd"
            | "addss"
            | "subss"
            | "mulss"
            | "divss"
            | "ucomisd"
            | "ucomiss"
            | "cvtsi2sdq"
            | "cvtsi2ssq"
            | "cvttsd2siq"
            | "cvttss2siq"
            | "cvtss2sd"
            | "cvtsd2ss"
    )
}

fn gpr(operand: &Operand) -> Option<(u8, u8)> {
    match operand {
        Operand::Reg(Reg::Gpr(number, width)) => Some((*number, *width)),
        _ => None,
    }
}

fn gpr64(operand: &Operand) -> Option<u8> {
    match operand {
        Operand::Reg(Reg::Gpr(number, 8)) => Some(*number),
        _ => None,
    }
}

fn xmm(operand: &Operand) -> Option<u8> {
    match operand {
        Operand::Reg(Reg::Xmm(number)) => Some(*number),
        _ => None,
    }
}

fn emit_rex(out: &mut Encoded, w: bool, r: u8, x: u8, b: u8) {
    if w || r >= 8 || x >= 8 || b >= 8 {
        let rex = 0x40
            | (u8::from(w) << 3)
            | (((r >> 3) & 1) << 2)
            | (((x >> 3) & 1) << 1)
            | ((b >> 3) & 1);
        out.bytes.push(rex);
    }
}

fn modrm(out: &mut Encoded, mode: u8, reg: u8, rm: u8) {
    out.bytes.push((mode << 6) | ((reg & 7) << 3) | (rm & 7));
}

/// Emit a memory operand as the r/m field; returns (r, x, b) REX bits.
fn emit_mem(
    out: &mut Encoded,
    mem: &Mem,
    reg_field: u8,
    labels: &Labels,
    section: usize,
    instruction_end: u64,
) -> (u8, u8, u8) {
    if let Some(label) = &mem.rip {
        modrm(out, 0, reg_field, 5);
        if let Some((target_section, target_offset)) = labels.get(label) {
            if *target_section == section {
                let displacement = *target_offset as i64 - instruction_end as i64;
                out.bytes
                    .extend_from_slice(&(displacement as i32).to_le_bytes());
                return (0, 0, 0);
            }
        }
        out.relocs
            .push((out.bytes.len(), RelocKind::Pc32, label.clone(), -4));
        out.bytes.extend_from_slice(&[0u8; 4]);
        return (0, 0, 0);
    }

    let base = mem.base;
    let index = mem.index;
    let (b, x) = (base.unwrap_or(0), index.unwrap_or(0));
    let (mode, needs_sib) = if index.is_some() || base == Some(4) || base == Some(12) {
        let mode = if mem.disp == 0 && base != Some(5) && base != Some(13) {
            0
        } else if (-128..=127).contains(&mem.disp) {
            1
        } else {
            2
        };
        (mode, true)
    } else if let Some(base) = base {
        let mode = if (-128..=127).contains(&mem.disp) {
            1
        } else {
            2
        };
        if mem.disp == 0 && base != 5 && base != 13 {
            (0, false)
        } else {
            (mode, false)
        }
    } else {
        // Absolute address through SIB with no base.
        (0, true)
    };
    // SIB with base rsp/r12 at mod=00 is the canonical no-displacement form
    // (`(%rsp)`, `(%r12)`); only rbp/r13 require an explicit disp8 there,
    // which the mode computation above already selects.

    modrm(
        out,
        mode,
        reg_field,
        if needs_sib { 4 } else { base.unwrap_or(5) },
    );
    if needs_sib {
        let scale_bits = match mem.scale {
            1 => 0,
            2 => 1,
            4 => 2,
            _ => 3,
        };
        let index_bits = if index.is_some() { x & 7 } else { 4 };
        out.bytes
            .push((scale_bits << 6) | (index_bits << 3) | (base.unwrap_or(5) & 7));
    }
    match mode {
        1 => out.bytes.push(mem.disp as i8 as u8),
        2 => out
            .bytes
            .extend_from_slice(&(mem.disp as i32).to_le_bytes()),
        // With no base register the SIB encoding requires a disp32 even at
        // mod=00; with a base register mod=00 means "no displacement".
        0 if needs_sib && base.is_none() => out
            .bytes
            .extend_from_slice(&(mem.disp as i32).to_le_bytes()),
        _ => {}
    }
    (0, x, b)
}

fn encode_movq(out: &mut Encoded, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err("`movq` expects two operands".to_string());
    }
    let (source, destination) = (&operands[0], &operands[1]);
    // xmm <-> gpr
    if let (Some(source_xmm), Some((destination_gpr, 8))) = (xmm(source), gpr(destination)) {
        out.bytes.push(0x66);
        emit_rex(out, true, source_xmm, 0, destination_gpr);
        out.bytes.extend_from_slice(&[0x0f, 0x7e]);
        modrm(out, 3, source_xmm, destination_gpr);
        return Ok(());
    }
    if let (Some((source_gpr, 8)), Some(destination_xmm)) = (gpr(source), xmm(destination)) {
        out.bytes.push(0x66);
        emit_rex(out, true, destination_xmm, 0, source_gpr);
        out.bytes.extend_from_slice(&[0x0f, 0x6e]);
        modrm(out, 3, destination_xmm, source_gpr);
        return Ok(());
    }

    match (source, destination) {
        (Operand::Imm(value), Operand::Reg(Reg::Gpr(number, 8))) => {
            emit_rex(out, true, 0, 0, *number);
            out.bytes.push(0xc7);
            modrm(out, 3, 0, *number);
            out.bytes.extend_from_slice(&(*value as i32).to_le_bytes());
        }
        (
            Operand::Reg(Reg::Gpr(source_number, 8)),
            Operand::Reg(Reg::Gpr(destination_number, 8)),
        ) => {
            emit_rex(out, true, *source_number, 0, *destination_number);
            out.bytes.push(0x89);
            modrm(out, 3, *source_number, *destination_number);
        }
        (Operand::Imm(value), Operand::Mem(mem)) => {
            emit_rex(out, true, 0, mem.index.unwrap_or(0), mem.base.unwrap_or(0));
            out.bytes.push(0xc7);
            emit_mem(out, mem, 0, &Labels::new(), 0, 0);
            out.bytes.extend_from_slice(&(*value as i32).to_le_bytes());
        }
        (Operand::Reg(Reg::Gpr(source_number, 8)), Operand::Mem(mem)) => {
            emit_rex(
                out,
                true,
                *source_number,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x89);
            let (_, _, _) = emit_mem(out, mem, *source_number, &Labels::new(), 0, 0);
        }
        (Operand::Mem(mem), Operand::Reg(Reg::Gpr(destination_number, 8))) => {
            emit_rex(
                out,
                true,
                *destination_number,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x8b);
            let (_, _, _) = emit_mem(out, mem, *destination_number, &Labels::new(), 0, 0);
        }
        _ => return Err("unsupported `movq` operand combination".to_string()),
    }
    Ok(())
}

fn encode_movl(out: &mut Encoded, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err("`movl` expects two operands".to_string());
    }
    match (&operands[0], &operands[1]) {
        (Operand::Imm(value), Operand::Reg(Reg::Gpr(number, 4))) => {
            emit_rex(out, false, 0, 0, *number);
            out.bytes.push(0xb8 + (number & 7));
            out.bytes.extend_from_slice(&(*value as i32).to_le_bytes());
        }
        (Operand::Reg(Reg::Gpr(source, 4)), Operand::Reg(Reg::Gpr(destination, 4))) => {
            emit_rex(out, false, *source, 0, *destination);
            out.bytes.push(0x89);
            modrm(out, 3, *source, *destination);
        }
        (Operand::Reg(Reg::Gpr(source, 4)), Operand::Mem(mem)) => {
            emit_rex(
                out,
                false,
                *source,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x89);
            emit_mem(out, mem, *source, &Labels::new(), 0, 0);
        }
        (Operand::Mem(mem), Operand::Reg(Reg::Gpr(destination, 4))) => {
            emit_rex(
                out,
                false,
                *destination,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x8b);
            emit_mem(out, mem, *destination, &Labels::new(), 0, 0);
        }
        _ => return Err("unsupported `movl` operand combination".to_string()),
    }
    Ok(())
}

/// `movb`/`movw` for the 1/2-byte memory accesses emitted by the M21A unsafe
/// load/store intrinsics.
fn encode_mov_width(out: &mut Encoded, operands: &[Operand], width: u8) -> Result<(), String> {
    if operands.len() != 2 {
        return Err(format!("`mov{width}` expects two operands"));
    }
    match (&operands[0], &operands[1]) {
        (Operand::Reg(Reg::Gpr(source, actual)), Operand::Mem(mem)) if *actual == width => {
            emit_rex(
                out,
                false,
                *source,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x88);
            emit_mem(out, mem, *source, &Labels::new(), 0, 0);
        }
        (Operand::Mem(mem), Operand::Reg(Reg::Gpr(destination, actual))) if *actual == width => {
            emit_rex(
                out,
                false,
                *destination,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(0x8a);
            emit_mem(out, mem, *destination, &Labels::new(), 0, 0);
        }
        _ => {
            return Err(format!(
                "unsupported `mov{}` operand combination",
                if width == 1 { "b" } else { "w" }
            ))
        }
    }
    Ok(())
}

fn encode_movabsq(out: &mut Encoded, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err("`movabsq` expects two operands".to_string());
    }
    match (&operands[0], &operands[1]) {
        (Operand::Imm(value), Operand::Reg(Reg::Gpr(number, 8))) => {
            emit_rex(out, true, 0, 0, *number);
            out.bytes.push(0xb8 + (number & 7));
            out.bytes.extend_from_slice(&(*value as u64).to_le_bytes());
        }
        _ => return Err("unsupported `movabsq` operand combination".to_string()),
    }
    Ok(())
}

fn encode_mov_extend(
    out: &mut Encoded,
    mnemonic: &str,
    operands: &[Operand],
) -> Result<(), String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let (source_width, instruction, wide) = match mnemonic {
        "movsbq" => (1, 0x0fbeu16, true),
        "movswq" => (2, 0x0fbf, true),
        "movslq" => (4, 0x0063, true),
        "movzbq" => (1, 0x0fb6, true),
        "movzwq" => (2, 0x0fb7, true),
        "movzbl" => (1, 0x0fb6, false),
        _ => return Err(format!("unsupported extension `{mnemonic}`")),
    };
    let (source, destination) = (&operands[0], &operands[1]);
    let (destination_number, destination_width) =
        gpr(destination).ok_or_else(|| format!("`{mnemonic}` destination must be a register"))?;
    let expected_destination = if wide { 8 } else { 4 };
    if destination_width != expected_destination {
        return Err(format!("`{mnemonic}` destination width mismatch"));
    }
    let source_number = match source {
        Operand::Reg(Reg::Gpr(number, actual_width)) => {
            if *actual_width != source_width {
                return Err(format!(
                    "`{mnemonic}` source width mismatch (got {actual_width} bytes)"
                ));
            }
            *number
        }
        Operand::Mem(mem) => {
            // The mnemonic fixes the loaded width; the memory operand carries
            // no width of its own.
            emit_rex(
                out,
                wide,
                destination_number,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            if instruction > 0xff {
                out.bytes.push((instruction >> 8) as u8);
            }
            out.bytes.push(instruction as u8);
            emit_mem(out, mem, destination_number, &Labels::new(), 0, 0);
            return Ok(());
        }
        _ => return Err(format!("`{mnemonic}` source must be a register or memory")),
    };
    emit_rex(out, wide, destination_number, 0, source_number);
    if instruction > 0xff {
        out.bytes.push((instruction >> 8) as u8);
    }
    out.bytes.push(instruction as u8);
    modrm(out, 3, destination_number, source_number);
    Ok(())
}

fn encode_leaq(
    out: &mut Encoded,
    operands: &[Operand],
    labels: &Labels,
    section: usize,
    offset: u64,
) -> Result<(), String> {
    if operands.len() != 2 {
        return Err("`leaq` expects two operands".to_string());
    }
    let Operand::Mem(mem) = &operands[0] else {
        return Err("`leaq` source must be memory".to_string());
    };
    let destination = gpr64(&operands[1]).ok_or("`leaq` destination must be a 64-bit register")?;
    emit_rex(
        out,
        true,
        destination,
        mem.index.unwrap_or(0),
        mem.base.unwrap_or(0),
    );
    out.bytes.push(0x8d);
    // `lea` with a RIP-relative operand is always 7 bytes (REX.W + opcode +
    // ModRM + disp32).
    emit_mem(out, mem, destination, labels, section, offset + 7);
    Ok(())
}

fn encode_push_pop(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let number = gpr64(&operands[0]).ok_or_else(|| format!("`{mnemonic}` expects a register"))?;
    emit_rex(out, false, 0, 0, number);
    out.bytes.push(if mnemonic == "pushq" {
        0x50 + (number & 7)
    } else {
        0x58 + (number & 7)
    });
    Ok(())
}

fn alu_opcode(mnemonic: &str) -> (u8, u8) {
    match mnemonic {
        "addq" | "addl" | "addb" => (0x01, 0),
        "orq" | "orl" | "orb" => (0x09, 1),
        "andq" | "andl" | "andb" => (0x21, 4),
        "subq" | "subl" | "subb" => (0x29, 5),
        "xorq" | "xorl" | "xorb" => (0x31, 6),
        "cmpq" | "cmpl" | "cmpb" => (0x39, 7),
        "testq" | "testl" => (0x85, 0),
        _ => (0x01, 0),
    }
}

fn encode_alu(
    out: &mut Encoded,
    mnemonic: &str,
    operands: &[Operand],
    width: u8,
) -> Result<(), String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let (opcode, group) = alu_opcode(mnemonic);
    let wide = width == 8;
    match (&operands[0], &operands[1]) {
        (Operand::Reg(Reg::Gpr(source, source_width)), Operand::Reg(Reg::Gpr(destination, _))) => {
            if *source_width != width {
                return Err(format!("`{mnemonic}` source width mismatch"));
            }
            // 8-bit ALU reg-reg forms use the opcode one below the wide form
            // (`and` 0x21 -> 0x20, `or` 0x09 -> 0x08, ...).
            let opcode = if width == 1 { opcode - 1 } else { opcode };
            emit_rex(out, wide, *source, 0, *destination);
            out.bytes.push(opcode);
            modrm(out, 3, *source, *destination);
        }
        (Operand::Imm(value), Operand::Reg(Reg::Gpr(destination, _))) => {
            if mnemonic == "testq" || mnemonic == "testl" {
                return Err(format!("`{mnemonic}` with an immediate is not supported"));
            }
            let fits_byte = (-128..=127).contains(value);
            if width == 1 {
                emit_rex(out, false, 0, 0, *destination);
                out.bytes.push(0x80);
                modrm(out, 3, group, *destination);
                out.bytes.push(*value as u8);
            } else if fits_byte {
                emit_rex(out, wide, 0, 0, *destination);
                out.bytes.push(0x83);
                modrm(out, 3, group, *destination);
                out.bytes.push(*value as u8);
            } else if width == 4 && *destination == 0 && mnemonic == "xorl" {
                out.bytes.push(0x35);
                out.bytes.extend_from_slice(&(*value as i32).to_le_bytes());
            } else {
                emit_rex(out, wide, 0, 0, *destination);
                out.bytes.push(0x81);
                modrm(out, 3, group, *destination);
                out.bytes.extend_from_slice(&(*value as i32).to_le_bytes());
            }
        }
        (Operand::Reg(Reg::Gpr(source, source_width)), Operand::Mem(mem)) => {
            if *source_width != width {
                return Err(format!("`{mnemonic}` source width mismatch"));
            }
            emit_rex(
                out,
                wide,
                *source,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes.push(opcode);
            emit_mem(out, mem, *source, &Labels::new(), 0, 0);
        }
        (Operand::Mem(mem), Operand::Reg(Reg::Gpr(destination, _))) => {
            emit_rex(
                out,
                wide,
                *destination,
                mem.index.unwrap_or(0),
                mem.base.unwrap_or(0),
            );
            out.bytes
                .push(if opcode == 0x85 { 0x85 } else { opcode + 2 });
            emit_mem(out, mem, *destination, &Labels::new(), 0, 0);
        }
        _ => return Err(format!("unsupported `{mnemonic}` operand combination")),
    }
    Ok(())
}

fn encode_imul(out: &mut Encoded, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err("`imulq` expects two operands".to_string());
    }
    let source = gpr64(&operands[0]).ok_or("`imulq` source must be a register")?;
    let destination = gpr64(&operands[1]).ok_or("`imulq` destination must be a register")?;
    emit_rex(out, true, destination, 0, source);
    out.bytes.extend_from_slice(&[0x0f, 0xaf]);
    modrm(out, 3, destination, source);
    Ok(())
}

fn encode_mul_div(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let source = gpr64(&operands[0]).ok_or_else(|| format!("`{mnemonic}` expects a register"))?;
    let group = match mnemonic {
        "mulq" => 4,
        "divq" => 6,
        _ => 7,
    };
    emit_rex(out, true, 0, 0, source);
    out.bytes.push(0xf7);
    modrm(out, 3, group, source);
    Ok(())
}

fn encode_unary(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let register = gpr64(&operands[0]).ok_or_else(|| format!("`{mnemonic}` expects a register"))?;
    let group = if mnemonic == "negq" { 3 } else { 2 };
    emit_rex(out, true, 0, 0, register);
    out.bytes.push(0xf7);
    modrm(out, 3, group, register);
    Ok(())
}

fn encode_shift(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let count =
        gpr(&operands[0]).ok_or_else(|| format!("`{mnemonic}` count must be a register"))?;
    if count != (1, 1) {
        return Err(format!("`{mnemonic}` only supports `%cl` as the count"));
    }
    let destination = gpr64(&operands[1])
        .ok_or_else(|| format!("`{mnemonic}` destination must be a register"))?;
    let group = match mnemonic {
        "shlq" => 4,
        "shrq" => 5,
        _ => 7,
    };
    emit_rex(out, true, 0, 0, destination);
    out.bytes.push(0xd3);
    modrm(out, 3, group, destination);
    Ok(())
}

fn condition_code(mnemonic: &str) -> Option<u8> {
    Some(match mnemonic {
        "jo" => 0,
        "jno" => 1,
        "jb" | "jc" => 2,
        "jae" | "jnc" => 3,
        "je" => 4,
        "jne" => 5,
        "jbe" => 6,
        "ja" => 7,
        "js" => 8,
        "jns" => 9,
        "jp" => 10,
        "jnp" => 11,
        "jl" => 12,
        "jge" => 13,
        "jle" => 14,
        "jg" => 15,
        _ => return None,
    })
}

fn encode_jump(
    out: &mut Encoded,
    mnemonic: &str,
    operands: &[Operand],
    labels: &Labels,
    section: usize,
    offset: u64,
) -> Result<(), String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let Operand::Label(target) = &operands[0] else {
        return Err(format!("`{mnemonic}` expects a label"));
    };
    let length = if mnemonic == "jmp" { 5 } else { 6 };
    if mnemonic == "jmp" {
        out.bytes.push(0xe9);
    } else {
        let code = condition_code(mnemonic).ok_or_else(|| format!("bad jump `{mnemonic}`"))?;
        out.bytes.extend_from_slice(&[0x0f, 0x80 + code]);
    }
    emit_relative(
        out,
        target,
        labels,
        section,
        offset,
        length,
        RelocKind::Pc32,
    );
    Ok(())
}

fn emit_relative(
    out: &mut Encoded,
    target: &str,
    labels: &Labels,
    section: usize,
    offset: u64,
    length: u64,
    kind: RelocKind,
) {
    if let Some((target_section, target_offset)) = labels.get(target) {
        if *target_section == section {
            let displacement = *target_offset as i64 - (offset + length) as i64;
            out.bytes
                .extend_from_slice(&(displacement as i32).to_le_bytes());
            return;
        }
    }
    out.relocs
        .push((out.bytes.len(), kind, target.to_string(), -4));
    out.bytes.extend_from_slice(&[0u8; 4]);
}

fn encode_call(
    out: &mut Encoded,
    operands: &[Operand],
    labels: &Labels,
    section: usize,
    offset: u64,
) -> Result<(), String> {
    if operands.len() != 1 {
        return Err("`call` expects one operand".to_string());
    }
    match &operands[0] {
        Operand::Indirect(Reg::Gpr(number, _)) => {
            emit_rex(out, false, 0, 0, *number);
            out.bytes.push(0xff);
            modrm(out, 3, 2, *number);
        }
        Operand::Label(target) => {
            out.bytes.push(0xe8);
            emit_relative(out, target, labels, section, offset, 5, RelocKind::Plt32);
        }
        Operand::Reg(Reg::Gpr(number, _)) => {
            emit_rex(out, false, 0, 0, *number);
            out.bytes.push(0xff);
            modrm(out, 3, 2, *number);
        }
        _ => return Err("unsupported `call` operand".to_string()),
    }
    Ok(())
}

fn encode_setcc(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let suffix = &mnemonic[3..];
    let code = match suffix {
        "e" => 4,
        "ne" => 5,
        "l" => 12,
        "le" => 14,
        "g" => 15,
        "ge" => 13,
        "b" => 2,
        "be" => 6,
        "a" => 7,
        "ae" => 3,
        "p" => 10,
        "np" => 11,
        other => return Err(format!("unsupported setcc `{other}`")),
    };
    let (register, width) =
        gpr(&operands[0]).ok_or_else(|| format!("`{mnemonic}` expects a register"))?;
    if width != 1 {
        return Err(format!("`{mnemonic}` expects an 8-bit register"));
    }
    emit_rex(out, false, 0, 0, register);
    out.bytes.extend_from_slice(&[0x0f, 0x90 + code]);
    modrm(out, 3, 0, register);
    Ok(())
}

fn encode_sse(out: &mut Encoded, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    match mnemonic {
        "addsd" | "subsd" | "mulsd" | "divsd" | "addss" | "subss" | "mulss" | "divss" => {
            let destination = xmm(&operands[1]).ok_or("SSE destination must be an xmm register")?;
            let source = xmm(&operands[0]).ok_or("SSE source must be an xmm register")?;
            let (prefix, opcode) = if mnemonic.ends_with("sd") {
                (
                    0xf2u8,
                    match &mnemonic[..3] {
                        "add" => 0x58,
                        "sub" => 0x5c,
                        "mul" => 0x59,
                        _ => 0x5e,
                    },
                )
            } else {
                (
                    0xf3u8,
                    match &mnemonic[..3] {
                        "add" => 0x58,
                        "sub" => 0x5c,
                        "mul" => 0x59,
                        _ => 0x5e,
                    },
                )
            };
            out.bytes.push(prefix);
            emit_rex(out, false, destination, 0, 0);
            out.bytes.extend_from_slice(&[0x0f, opcode]);
            modrm(out, 3, destination, source);
        }
        "ucomisd" | "ucomiss" => {
            let destination = xmm(&operands[1]).ok_or("ucomi destination must be xmm")?;
            let source = xmm(&operands[0]).ok_or("ucomi source must be xmm")?;
            if mnemonic == "ucomisd" {
                out.bytes.push(0x66);
            }
            emit_rex(out, false, destination, 0, 0);
            out.bytes.extend_from_slice(&[0x0f, 0x2e]);
            modrm(out, 3, destination, source);
        }
        "cvtsi2sdq" | "cvtsi2ssq" => {
            let destination = xmm(&operands[1]).ok_or("cvtsi2s destination must be xmm")?;
            let source = gpr64(&operands[0]).ok_or("cvtsi2s source must be a 64-bit register")?;
            out.bytes
                .push(if mnemonic.ends_with('q') && mnemonic.contains("ss") {
                    0xf3
                } else {
                    0xf2
                });
            emit_rex(out, true, destination, 0, source);
            out.bytes.extend_from_slice(&[0x0f, 0x2a]);
            modrm(out, 3, destination, source);
        }
        "cvttsd2siq" | "cvttss2siq" => {
            let destination =
                gpr64(&operands[1]).ok_or("cvttsi destination must be a 64-bit register")?;
            let source = xmm(&operands[0]).ok_or("cvttsi source must be xmm")?;
            out.bytes
                .push(if mnemonic.contains("ss") { 0xf3 } else { 0xf2 });
            emit_rex(out, true, destination, 0, 0);
            out.bytes.extend_from_slice(&[0x0f, 0x2c]);
            modrm(out, 3, destination, source);
        }
        "cvtss2sd" | "cvtsd2ss" => {
            let destination = xmm(&operands[1]).ok_or("cvt destination must be xmm")?;
            let source = xmm(&operands[0]).ok_or("cvt source must be xmm")?;
            out.bytes
                .push(if mnemonic == "cvtss2sd" { 0xf3 } else { 0xf2 });
            emit_rex(out, false, destination, 0, 0);
            out.bytes.extend_from_slice(&[0x0f, 0x5a]);
            modrm(out, 3, destination, source);
        }
        _ => return Err(format!("unsupported SSE instruction `{mnemonic}`")),
    }
    Ok(())
}
