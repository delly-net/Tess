//! Self-hosted DWARF 4 line/info tables and `.eh_frame` (v0.5 M22E).
//!
//! The MIR backend emits `.file`/`.loc` directives when `--debug` is
//! requested; [`crate::asm::assemble_with_debug`] resolves them to
//! section-relative offsets. This module turns that side information plus the
//! assembled object's function symbols into standard `.debug_*` sections and a
//! minimal `.eh_frame` (one FDE per function with the standard `rbp` frame
//! pointer rule). Address operands are emitted as relocations so `tess-link`
//! can patch them with the final executable addresses.
//!
//! Scope: ELF64 Linux x86-64 and COFF x64 (Windows) objects. Linux also gets a
//! minimal `.eh_frame`; Windows uses the COFF writer's `.pdata`/`.xdata`
//! unwind data and only carries the `.debug_*` sections. Since M22V each
//! function also records its parameters and source-level locals as
//! `DW_TAG_formal_parameter` / `DW_TAG_variable` children with `rbp`-based
//! `DW_OP_fbreg` locations and type DIEs. Since M22W, locals declared inside a
//! nested lexical scope also get a `.debug_loc` location list covering exactly
//! that scope, so debuggers hide them once the scope ends. PDB and
//! `.debug_ranges` are still not emitted; section contents are deterministic
//! (fixed order, no timestamps, only the final path component is stored).

use crate::asm::{DebugInfo, DebugVariable};
use crate::obj::{ObjectFile, ObjectFormat, RelocKind, Relocation, SectionKind, Symbol};

const DW_TAG_COMPILE_UNIT: u64 = 0x11;
const DW_TAG_POINTER_TYPE: u64 = 0x0f;
const DW_TAG_BASE_TYPE: u64 = 0x24;
const DW_TAG_SUBPROGRAM: u64 = 0x2e;
const DW_TAG_FORMAL_PARAMETER: u64 = 0x05;
const DW_TAG_VARIABLE: u64 = 0x34;

const DW_AT_NAME: u64 = 0x03;
const DW_AT_STMT_LIST: u64 = 0x10;
const DW_AT_LOW_PC: u64 = 0x11;
const DW_AT_HIGH_PC: u64 = 0x12;
const DW_AT_LANGUAGE: u64 = 0x13;
const DW_AT_PRODUCER: u64 = 0x25;
const DW_AT_EXTERNAL: u64 = 0x3f;
const DW_AT_LOCATION: u64 = 0x02;
const DW_AT_FRAME_BASE: u64 = 0x40;
const DW_AT_TYPE: u64 = 0x49;
const DW_AT_ENCODING: u64 = 0x3e;
const DW_AT_BYTE_SIZE: u64 = 0x0b;

const DW_FORM_ADDR: u64 = 0x01;
const DW_FORM_DATA1: u64 = 0x0b;
const DW_FORM_STRP: u64 = 0x0e;
const DW_FORM_REF4: u64 = 0x13;
const DW_FORM_SEC_OFFSET: u64 = 0x17;
const DW_FORM_EXPRLOC: u64 = 0x18;
const DW_FORM_FLAG_PRESENT: u64 = 0x19;

const DW_ATE_ADDRESS: u8 = 0x01;

const DW_OP_FBREG: u8 = 0x91;
const DW_OP_REG6: u8 = 0x56; // DW_OP_reg6 = rbp

/// Size of a DWARF 4 compilation unit header (unit_length, version,
/// abbrev_offset, address_size).
const CU_HEADER_SIZE: u32 = 11;

const DW_LANG_C99: u8 = 0x0c;

const DW_LNS_COPY: u8 = 1;
const DW_LNS_ADVANCE_PC: u8 = 2;
const DW_LNS_ADVANCE_LINE: u8 = 3;
const DW_LNS_SET_COLUMN: u8 = 5;
const DW_LNE_END_SEQUENCE: u8 = 1;
const DW_LNE_SET_ADDRESS: u8 = 2;

const DW_CFA_ADVANCE_LOC: u8 = 0x40;
const DW_CFA_DEF_CFA: u8 = 0x0c;
const DW_CFA_DEF_CFA_OFFSET: u8 = 0x0e;
const DW_CFA_DEF_CFA_REGISTER: u8 = 0x0d;
const DW_CFA_OFFSET: u8 = 0x80;
const DW_CFA_NOP: u8 = 0x00;

const REG_RBP: u64 = 6;
const REG_RSP: u64 = 7;
const DWARF_RETURN_REG: u64 = 16;

struct FunctionRange<'a> {
    name: &'a str,
    value: u64,
    size: u64,
    stack_size: u32,
    prologue_size: u32,
    vars: Vec<DebugVariable>,
}

/// Append `.debug_*` (and, for ELF64, `.eh_frame`) sections to `object`
/// (v0.5 M22E/M22T).
pub fn attach(object: &mut ObjectFile, info: &DebugInfo) -> Result<(), String> {
    let emit_eh_frame = match object.format {
        ObjectFormat::Elf64 => true,
        // Windows x64 uses the COFF writer's `.pdata`/`.xdata` unwind data;
        // only the DWARF debug sections are appended (v0.5 M22T).
        ObjectFormat::CoffX64 => false,
    };
    let Some(text_index) = object
        .sections
        .iter()
        .position(|section| section.name == ".text")
    else {
        return Ok(());
    };
    let mut vars_by_function: std::collections::BTreeMap<&str, Vec<DebugVariable>> =
        std::collections::BTreeMap::new();
    for variable in &info.vars {
        vars_by_function
            .entry(variable.function.as_str())
            .or_default()
            .push(variable.clone());
    }
    let mut functions: Vec<FunctionRange> = object
        .symbols
        .iter()
        .filter(|symbol| symbol.function && symbol.section == Some(text_index) && symbol.size > 0)
        .map(|symbol| FunctionRange {
            name: symbol.name.as_str(),
            value: symbol.value,
            size: symbol.size,
            stack_size: symbol.stack_size,
            prologue_size: symbol.prologue_size,
            vars: vars_by_function
                .get(symbol.name.as_str())
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    functions.sort_by(|left, right| {
        left.value
            .cmp(&right.value)
            .then_with(|| left.name.cmp(right.name))
    });

    let file = info
        .file
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("input.tess");
    let file = logical_file_name(file);

    // `.debug_str`: producer, file, function names, then the sorted type
    // labels and variable names (v0.5 M22V). The order is fixed so builds stay
    // byte-for-byte deterministic.
    let mut debug_str = Vec::new();
    let producer_offset = intern_str(&mut debug_str, "Tess compiler (self-hosted MIR backend)");
    let file_offset = intern_str(&mut debug_str, &file);
    let mut name_offsets = Vec::with_capacity(functions.len());
    for function in &functions {
        name_offsets.push(intern_str(&mut debug_str, function.name));
    }
    let mut type_keys: std::collections::BTreeSet<TypeKey> = std::collections::BTreeSet::new();
    for function in &functions {
        for variable in &function.vars {
            type_keys.insert(type_key(variable));
        }
    }
    let mut type_offsets: std::collections::BTreeMap<TypeKey, u32> =
        std::collections::BTreeMap::new();
    for key in &type_keys {
        type_offsets.insert(key.clone(), intern_str(&mut debug_str, &key.0));
    }
    let mut var_name_offsets: std::collections::BTreeMap<String, u32> =
        std::collections::BTreeMap::new();
    for function in &functions {
        for variable in &function.vars {
            if !var_name_offsets.contains_key(&variable.name) {
                let offset = intern_str(&mut debug_str, &variable.name);
                var_name_offsets.insert(variable.name.clone(), offset);
            }
        }
    }

    let text_lines: Vec<&crate::asm::DebugLineEntry> = info
        .lines
        .iter()
        .filter(|entry| entry.section == text_index)
        .collect();

    // Lexical scope boundaries from `.tessdbgscope` (v0.5 M22W), keyed by
    // function symbol and stack slot. Only nested-scope locals carry them.
    let mut scope_marks: std::collections::BTreeMap<(&str, u32), (Option<u64>, Option<u64>)> =
        std::collections::BTreeMap::new();
    for mark in &info.scopes {
        if mark.section != text_index {
            continue;
        }
        let entry = scope_marks
            .entry((mark.function.as_str(), mark.slot))
            .or_insert((None, None));
        if mark.start {
            entry.0 = Some(mark.offset);
        } else {
            entry.1 = Some(mark.offset);
        }
    }
    let (debug_loc, loc_relocs, loc_offsets) = build_debug_loc(&functions, &scope_marks);

    let (debug_line, line_relocs) = build_debug_line(file.as_bytes(), &functions, &text_lines);
    let debug_abbrev = build_debug_abbrev();
    let (debug_info, info_relocs) = build_debug_info(
        &functions,
        producer_offset,
        file_offset,
        &name_offsets,
        &type_keys,
        &type_offsets,
        &var_name_offsets,
        &loc_offsets,
    );
    let eh_frame = if emit_eh_frame {
        Some(build_eh_frame(&functions))
    } else {
        None
    };

    append_section(
        object,
        ".debug_abbrev",
        SectionKind::Debug,
        1,
        debug_abbrev,
        Vec::new(),
    );
    append_section(
        object,
        ".debug_info",
        SectionKind::Debug,
        1,
        debug_info,
        info_relocs
            .into_iter()
            .map(|(offset, symbol, addend, kind)| Relocation {
                offset,
                symbol,
                kind,
                addend,
            })
            .collect(),
    );
    append_section(
        object,
        ".debug_line",
        SectionKind::Debug,
        1,
        debug_line,
        line_relocs
            .into_iter()
            .map(|(offset, symbol, addend)| Relocation {
                offset,
                symbol,
                kind: RelocKind::Abs64,
                addend,
            })
            .collect(),
    );
    append_section(
        object,
        ".debug_str",
        SectionKind::Debug,
        1,
        debug_str,
        Vec::new(),
    );
    if !debug_loc.is_empty() {
        append_section(
            object,
            ".debug_loc",
            SectionKind::Debug,
            1,
            debug_loc,
            loc_relocs
                .into_iter()
                .map(|(offset, symbol, addend)| Relocation {
                    offset,
                    symbol,
                    kind: RelocKind::Abs64,
                    addend,
                })
                .collect(),
        );
        // `DW_AT_location` fields use `DW_FORM_sec_offset`; this local symbol
        // anchors the `.debug_loc` section so the linker can rewrite them to
        // merged output-section offsets (v0.5 M22W).
        let index = object.section_index(".debug_loc", SectionKind::Debug);
        object.symbols.push(Symbol {
            name: ".Ldebug_loc".to_string(),
            section: Some(index),
            value: 0,
            size: 0,
            global: false,
            function: false,
            prologue_size: 0,
            stack_size: 0,
        });
    }
    if let Some((eh_frame, eh_relocs)) = eh_frame {
        append_section(
            object,
            ".eh_frame",
            SectionKind::EhFrame,
            8,
            eh_frame,
            eh_relocs
                .into_iter()
                .map(|(offset, symbol)| Relocation {
                    offset,
                    symbol,
                    kind: RelocKind::Pc32,
                    addend: 0,
                })
                .collect(),
        );
    }
    Ok(())
}

fn append_section(
    object: &mut ObjectFile,
    name: &str,
    kind: SectionKind,
    align: u64,
    data: Vec<u8>,
    relocs: Vec<Relocation>,
) {
    let index = object.section_index(name, kind);
    let section = &mut object.sections[index];
    section.align = section.align.max(align);
    section.data = data;
    section.relocs = relocs;
}

/// Source name written into `.file`/`.loc` and the DWARF file table.
pub fn display_file(path: &str) -> String {
    logical_file_name(path)
}

/// Keep only the final path component so builds do not leak absolute paths.
fn logical_file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .trim()
        .to_string()
}

fn intern_str(debug_str: &mut Vec<u8>, text: &str) -> u32 {
    let offset = debug_str.len() as u32;
    debug_str.extend_from_slice(text.as_bytes());
    debug_str.push(0);
    offset
}

// ---------------------------------------------------------------------------
// DWARF line table
// ---------------------------------------------------------------------------

type AbsRelocs = Vec<(u64, String, i64)>;

/// `(label, byte size, DWARF encoding, pointer-like)` for a variable type.
type TypeKey = (String, u8, u8, bool);

fn type_key(variable: &DebugVariable) -> TypeKey {
    (
        variable.type_label.clone(),
        variable.size.min(u8::MAX as u64) as u8,
        variable.encoding,
        variable.encoding == DW_ATE_ADDRESS,
    )
}

fn build_debug_line(
    file: &[u8],
    functions: &[FunctionRange],
    lines: &[&crate::asm::DebugLineEntry],
) -> (Vec<u8>, AbsRelocs) {
    // minimum_instruction_length, maximum_operations_per_instruction (DWARF
    // 4), default_is_stmt, line_base, line_range, opcode_base.
    let mut header = vec![1u8, 1, 1, (-5i8) as u8, 14, 13];
    header.extend_from_slice(&[0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1]);
    header.push(0); // include_directories terminator (empty list)
    header.extend_from_slice(file);
    header.push(0); // file name terminator
    header.push(0); // directory index
    header.push(0); // modification time
    header.push(0); // file length
    header.push(0); // file_names terminator (DWARF 4 has no count)

    let mut program = Vec::new();
    let mut relocs: AbsRelocs = Vec::new();
    for function in functions {
        let mut rows: Vec<(u64, u32, u32)> = lines
            .iter()
            .filter(|entry| {
                entry.offset >= function.value && entry.offset < function.value + function.size
            })
            .map(|entry| (entry.offset, entry.line.max(1), entry.column))
            .collect();
        rows.sort();
        rows.dedup();
        if rows.is_empty() {
            continue;
        }

        // DW_LNE_set_address <64-bit address>
        program.push(0);
        push_uleb(&mut program, 9);
        program.push(DW_LNE_SET_ADDRESS);
        let address_at = (4 + 2 + 4 + header.len() + program.len()) as u64;
        program.extend_from_slice(&[0u8; 8]);
        relocs.push((
            address_at,
            function.name.to_string(),
            (rows[0].0 - function.value) as i64,
        ));

        let mut current_line: i64 = 1;
        let mut current_column: u32 = 0;
        let mut previous_offset = rows[0].0;
        for (index, (offset, line, column)) in rows.iter().enumerate() {
            if index > 0 {
                program.push(DW_LNS_ADVANCE_PC);
                push_uleb(&mut program, *offset - previous_offset);
            }
            let delta = *line as i64 - current_line;
            if delta != 0 {
                program.push(DW_LNS_ADVANCE_LINE);
                push_sleb(&mut program, delta);
                current_line = *line as i64;
            }
            if *column != current_column && *column > 0 {
                program.push(DW_LNS_SET_COLUMN);
                push_uleb(&mut program, *column as u64);
                current_column = *column;
            }
            program.push(DW_LNS_COPY);
            previous_offset = *offset;
        }
        program.push(0);
        push_uleb(&mut program, 1);
        program.push(DW_LNE_END_SEQUENCE);
    }

    let mut out = Vec::new();
    let unit_length = (2 + 4 + header.len() + program.len()) as u32;
    push_u32(&mut out, unit_length);
    push_u16(&mut out, 4);
    push_u32(&mut out, header.len() as u32);
    out.extend_from_slice(&header);
    out.extend_from_slice(&program);
    (out, relocs)
}

// ---------------------------------------------------------------------------
// DWARF location lists (`.debug_loc`, v0.5 M22W)
// ---------------------------------------------------------------------------

/// Frame-base location expression for a source-level variable.
fn fbreg_expr(variable: &DebugVariable) -> Vec<u8> {
    let mut expression = vec![DW_OP_FBREG];
    push_sleb(&mut expression, -variable.offset);
    expression
}

/// Build a `.debug_loc` location list per nested-scope local.
///
/// Each list starts with a base-address selection entry whose base is the
/// owning function (an `Abs64` relocation), so the remaining begin/end pairs
/// stay function-relative and survive section merging. Returns the section
/// bytes, the base-address relocations, and the per-variable list offsets
/// keyed by `(function, slot)`.
fn build_debug_loc(
    functions: &[FunctionRange],
    marks: &std::collections::BTreeMap<(&str, u32), (Option<u64>, Option<u64>)>,
) -> (
    Vec<u8>,
    AbsRelocs,
    std::collections::BTreeMap<(String, u32), u32>,
) {
    let mut out = Vec::new();
    let mut relocs: AbsRelocs = Vec::new();
    let mut offsets: std::collections::BTreeMap<(String, u32), u32> =
        std::collections::BTreeMap::new();
    for function in functions {
        for variable in &function.vars {
            if variable.parameter {
                continue;
            }
            let Some(slot) = variable.slot else {
                continue;
            };
            let Some(&(Some(start), Some(end))) = marks.get(&(function.name, slot)) else {
                continue;
            };
            if start < function.value
                || start >= end
                || end > function.value.saturating_add(function.size)
            {
                continue;
            }
            let entry_offset = out.len() as u32;
            offsets.insert((function.name.to_string(), slot), entry_offset);
            // Base address selection entry.
            out.extend_from_slice(&u64::MAX.to_le_bytes());
            let base_at = out.len() as u64;
            out.extend_from_slice(&[0u8; 8]);
            relocs.push((base_at, function.name.to_string(), 0));
            // Location range: begin/end offsets relative to the base.
            out.extend_from_slice(&(start - function.value).to_le_bytes());
            out.extend_from_slice(&(end - function.value).to_le_bytes());
            let expression = fbreg_expr(variable);
            out.extend_from_slice(&(expression.len() as u16).to_le_bytes());
            out.extend_from_slice(&expression);
            // End of list.
            out.extend_from_slice(&0u64.to_le_bytes());
            out.extend_from_slice(&0u64.to_le_bytes());
        }
    }
    (out, relocs, offsets)
}

// ---------------------------------------------------------------------------
// DWARF abbreviations and info
// ---------------------------------------------------------------------------

fn build_debug_abbrev() -> Vec<u8> {
    let mut out = Vec::new();
    // 1: compile unit, with children.
    push_uleb(&mut out, 1);
    push_uleb(&mut out, DW_TAG_COMPILE_UNIT);
    out.push(1);
    for (attribute, form) in [
        (DW_AT_PRODUCER, DW_FORM_STRP),
        (DW_AT_LANGUAGE, DW_FORM_DATA1),
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_LOW_PC, DW_FORM_ADDR),
        (DW_AT_HIGH_PC, DW_FORM_ADDR),
        (DW_AT_STMT_LIST, DW_FORM_SEC_OFFSET),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 2: subprogram, no children.
    push_uleb(&mut out, 2);
    push_uleb(&mut out, DW_TAG_SUBPROGRAM);
    out.push(0);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_LOW_PC, DW_FORM_ADDR),
        (DW_AT_HIGH_PC, DW_FORM_ADDR),
        (DW_AT_EXTERNAL, DW_FORM_FLAG_PRESENT),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 3: subprogram with children and a frame base of `rbp` (v0.5 M22V).
    push_uleb(&mut out, 3);
    push_uleb(&mut out, DW_TAG_SUBPROGRAM);
    out.push(1);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_LOW_PC, DW_FORM_ADDR),
        (DW_AT_HIGH_PC, DW_FORM_ADDR),
        (DW_AT_EXTERNAL, DW_FORM_FLAG_PRESENT),
        (DW_AT_FRAME_BASE, DW_FORM_EXPRLOC),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 4: formal parameter.
    push_uleb(&mut out, 4);
    push_uleb(&mut out, DW_TAG_FORMAL_PARAMETER);
    out.push(0);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_TYPE, DW_FORM_REF4),
        (DW_AT_LOCATION, DW_FORM_EXPRLOC),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 5: local variable.
    push_uleb(&mut out, 5);
    push_uleb(&mut out, DW_TAG_VARIABLE);
    out.push(0);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_TYPE, DW_FORM_REF4),
        (DW_AT_LOCATION, DW_FORM_EXPRLOC),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 6: scalar base type.
    push_uleb(&mut out, 6);
    push_uleb(&mut out, DW_TAG_BASE_TYPE);
    out.push(0);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_ENCODING, DW_FORM_DATA1),
        (DW_AT_BYTE_SIZE, DW_FORM_DATA1),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 7: opaque pointer-like type.
    push_uleb(&mut out, 7);
    push_uleb(&mut out, DW_TAG_POINTER_TYPE);
    out.push(0);
    for (attribute, form) in [(DW_AT_NAME, DW_FORM_STRP), (DW_AT_BYTE_SIZE, DW_FORM_DATA1)] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    // 8: local variable with a `.debug_loc` location list (v0.5 M22W).
    push_uleb(&mut out, 8);
    push_uleb(&mut out, DW_TAG_VARIABLE);
    out.push(0);
    for (attribute, form) in [
        (DW_AT_NAME, DW_FORM_STRP),
        (DW_AT_TYPE, DW_FORM_REF4),
        (DW_AT_LOCATION, DW_FORM_SEC_OFFSET),
    ] {
        push_uleb(&mut out, attribute);
        push_uleb(&mut out, form);
    }
    push_uleb(&mut out, 0);
    push_uleb(&mut out, 0);

    push_uleb(&mut out, 0); // end of abbreviation table
    out
}

fn build_debug_info(
    functions: &[FunctionRange],
    producer_offset: u32,
    file_offset: u32,
    name_offsets: &[u32],
    type_keys: &std::collections::BTreeSet<TypeKey>,
    type_offsets: &std::collections::BTreeMap<TypeKey, u32>,
    var_name_offsets: &std::collections::BTreeMap<String, u32>,
    loc_offsets: &std::collections::BTreeMap<(String, u32), u32>,
) -> (Vec<u8>, Vec<(u64, String, i64, RelocKind)>) {
    let mut entries = Vec::new();
    let mut markers: Vec<(usize, String, i64, RelocKind)> = Vec::new();

    // Compile-unit DIE (abbrev 1).
    push_uleb(&mut entries, 1);
    push_u32(&mut entries, producer_offset);
    entries.push(DW_LANG_C99);
    push_u32(&mut entries, file_offset);
    let cu_low_pc_at = entries.len();
    entries.extend_from_slice(&[0u8; 8]);
    let cu_high_pc_at = entries.len();
    entries.extend_from_slice(&[0u8; 8]);
    push_u32(&mut entries, 0); // stmt_list offset

    if let (Some(first), Some(last)) = (functions.first(), functions.last()) {
        markers.push((cu_low_pc_at, first.name.to_string(), 0, RelocKind::Abs64));
        markers.push((
            cu_high_pc_at,
            last.name.to_string(),
            last.size as i64,
            RelocKind::Abs64,
        ));
    }

    // Type DIEs come first so variables can reference them by CU-relative
    // `DW_FORM_ref4` offset (v0.5 M22V).
    let mut type_refs: std::collections::BTreeMap<TypeKey, u32> = Default::default();
    for key in type_keys {
        let die_at = entries.len() as u32;
        type_refs.insert(key.clone(), CU_HEADER_SIZE + die_at);
        push_uleb(&mut entries, if key.3 { 7 } else { 6 });
        push_u32(&mut entries, type_offsets[key]);
        if !key.3 {
            entries.push(key.2); // DW_AT_encoding
        }
        entries.push(key.1); // DW_AT_byte_size
    }

    for (index, function) in functions.iter().enumerate() {
        let has_vars = !function.vars.is_empty();
        push_uleb(&mut entries, if has_vars { 3 } else { 2 });
        push_u32(&mut entries, name_offsets[index]);
        let low_at = entries.len();
        entries.extend_from_slice(&[0u8; 8]);
        markers.push((low_at, function.name.to_string(), 0, RelocKind::Abs64));
        let high_at = entries.len();
        entries.extend_from_slice(&[0u8; 8]);
        markers.push((
            high_at,
            function.name.to_string(),
            function.size as i64,
            RelocKind::Abs64,
        ));
        if has_vars {
            // DW_AT_frame_base = DW_OP_reg6 (rbp), as `exprloc`.
            entries.push(1);
            entries.push(DW_OP_REG6);
            for variable in &function.vars {
                let loc_offset = variable.slot.and_then(|slot| {
                    loc_offsets
                        .get(&(function.name.to_string(), slot))
                        .copied()
                });
                if let Some(loc_offset) = loc_offset {
                    // Nested-scope local: `DW_AT_location` is a section offset
                    // into `.debug_loc` (v0.5 M22W).
                    push_uleb(&mut entries, 8);
                    push_u32(&mut entries, var_name_offsets[&variable.name]);
                    push_u32(&mut entries, type_refs[&type_key(variable)]);
                    let at = entries.len();
                    entries.extend_from_slice(&[0u8; 4]);
                    markers.push((
                        at,
                        ".Ldebug_loc".to_string(),
                        loc_offset as i64,
                        RelocKind::SecRel,
                    ));
                } else {
                    push_uleb(&mut entries, if variable.parameter { 4 } else { 5 });
                    push_u32(&mut entries, var_name_offsets[&variable.name]);
                    push_u32(&mut entries, type_refs[&type_key(variable)]);
                    let expression = fbreg_expr(variable);
                    push_uleb(&mut entries, expression.len() as u64);
                    entries.extend_from_slice(&expression);
                }
            }
            entries.push(0); // end of subprogram children
        }
    }
    entries.push(0); // end of children

    let mut out = Vec::new();
    let unit_length = (2 + 4 + 1 + entries.len()) as u32;
    push_u32(&mut out, unit_length);
    push_u16(&mut out, 4);
    push_u32(&mut out, 0); // abbrev offset
    out.push(8); // address size
    let entry_base = out.len();
    out.extend_from_slice(&entries);
    let relocs = markers
        .into_iter()
        .map(|(offset, symbol, addend, kind)| {
            ((entry_base + offset) as u64, symbol, addend, kind)
        })
        .collect();
    (out, relocs)
}

// ---------------------------------------------------------------------------
// `.eh_frame`
// ---------------------------------------------------------------------------

fn build_eh_frame(functions: &[FunctionRange]) -> (Vec<u8>, Vec<(u64, String)>) {
    let mut out = Vec::new();
    let mut relocs: Vec<(u64, String)> = Vec::new();

    let mut cie_insns = vec![
        DW_CFA_DEF_CFA,
        REG_RSP as u8,
        8,
        DW_CFA_OFFSET | DWARF_RETURN_REG as u8,
        1, // return address at cfa-8 (data alignment factor is -8)
    ];
    // The CIE (length + id + body) is padded to a multiple of 8 bytes.
    while (8 + 9 + cie_insns.len()) % 8 != 0 {
        cie_insns.push(DW_CFA_NOP);
    }
    let mut cie_body = Vec::new();
    cie_body.push(1); // version
    cie_body.extend_from_slice(b"zR\0");
    push_uleb(&mut cie_body, 1); // code alignment
    push_sleb(&mut cie_body, -8); // data alignment
    push_uleb(&mut cie_body, DWARF_RETURN_REG);
    push_uleb(&mut cie_body, 1); // augmentation data length
    cie_body.push(0x1b); // DW_EH_PE_pcrel | sdata4
    cie_body.extend_from_slice(&cie_insns);
    push_u32(&mut out, (4 + cie_body.len()) as u32);
    push_u32(&mut out, 0); // CIE id
    out.extend_from_slice(&cie_body);

    for function in functions {
        let mut insns = Vec::new();
        // pushq %rbp
        insns.push(DW_CFA_ADVANCE_LOC | 1);
        insns.push(DW_CFA_DEF_CFA_OFFSET);
        push_uleb(&mut insns, 16);
        insns.push(DW_CFA_OFFSET | REG_RBP as u8);
        push_uleb(&mut insns, 2); // CFA-16 (data alignment factor is -8)
                                  // movq %rsp, %rbp
        insns.push(DW_CFA_ADVANCE_LOC | 3);
        insns.push(DW_CFA_DEF_CFA_REGISTER);
        push_uleb(&mut insns, REG_RBP);
        // subq $frame, %rsp (only when the function allocates frame slots)
        if function.stack_size > 0 {
            let prologue = function.prologue_size.max(4) as u64;
            let delta = prologue.saturating_sub(4);
            if delta > 0 {
                push_cfa_advance(&mut insns, delta);
                insns.push(DW_CFA_DEF_CFA_OFFSET);
                push_uleb(&mut insns, 16 + function.stack_size as u64);
            }
        }
        // Total entry size = 4-byte length field + CIE pointer + 4-byte
        // pc-relative initial location + range + augmentation length +
        // instructions.
        while (4 + 4 + 4 + 4 + 1 + insns.len()) % 8 != 0 {
            insns.push(DW_CFA_NOP);
        }
        let fde_start = out.len();
        let length = 4 + 4 + 4 + 1 + insns.len();
        push_u32(&mut out, length as u32);
        push_u32(&mut out, (fde_start + 4) as u32); // CIE pointer
        let initial_at = out.len() as u64;
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(function.size as u32).to_le_bytes());
        out.push(0); // augmentation data length
        out.extend_from_slice(&insns);
        relocs.push((initial_at, function.name.to_string()));
    }
    push_u32(&mut out, 0); // terminator
    (out, relocs)
}

fn push_cfa_advance(insns: &mut Vec<u8>, mut delta: u64) {
    while delta > 0 {
        let step = delta.min(63);
        insns.push(DW_CFA_ADVANCE_LOC | step as u8);
        delta -= step;
    }
}

// ---------------------------------------------------------------------------
// LEB128 / byte helpers
// ---------------------------------------------------------------------------

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}
