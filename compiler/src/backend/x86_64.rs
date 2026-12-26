//! x86-64 System V assembly emitter (v0.5 M19).
//!
//! Consumes the target-independent MIR and emits AT&amp;T assembly for Linux
//! x86-64. The emitter is deliberately simple: every virtual register and
//! stack slot gets a fixed 8-byte frame slot, and each instruction loads its
//! operands from the frame and stores its result back. There is no register
//! allocator yet; correctness and determinism take priority over speed.
//!
//! Aggregate representation matches `lower.rs`:
//!
//! * `Struct` is a heap pointer to `8 * field_count` bytes;
//! * `Enum` is a heap pointer to `{ i64 tag; payload... }`;
//! * `Array`/`[T; N]` is a pointer to the runtime `TessArray { len, data }`;
//! * `String` is a pointer to the runtime `TessStr { rc, len, data }`;
//! * every array element occupies 8 bytes.
//!
//! The emitted program is encoded by the self-hosted assembler and linked with
//! `tess-link` against the Tess runtime archive; no external `as`/`cc` is used.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::mir::*;

const IMMORTAL_STR_RC: &str = "0x7fffffffffffffff";

const SYSV_GP_REGS: [&str; 6] = ["%rdi", "%rsi", "%rdx", "%rcx", "%r8", "%r9"];
const SYSV_FP_REGS: [&str; 8] = [
    "%xmm0", "%xmm1", "%xmm2", "%xmm3", "%xmm4", "%xmm5", "%xmm6", "%xmm7",
];
const WIN64_GP_REGS: [&str; 4] = ["%rcx", "%rdx", "%r8", "%r9"];
const WIN64_FP_REGS: [&str; 4] = ["%xmm0", "%xmm1", "%xmm2", "%xmm3"];

/// Calling-convention differences between SysV AMD64 and Win64 (v0.5 M22M).
///
/// The emitter is a stack-slot machine, so a target only changes parameter
/// registers, the shadow space, the stack-argument offset and whether `rdi`
/// / `rsi` (nonvolatile under Win64) must be saved by the callee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetAbi {
    SysV,
    Win64,
}

impl TargetAbi {
    fn for_target(target: &str) -> Self {
        if target.contains("windows") {
            TargetAbi::Win64
        } else {
            TargetAbi::SysV
        }
    }

    fn gp_regs(self) -> &'static [&'static str] {
        match self {
            TargetAbi::SysV => &SYSV_GP_REGS,
            TargetAbi::Win64 => &WIN64_GP_REGS,
        }
    }

    fn fp_regs(self) -> &'static [&'static str] {
        match self {
            TargetAbi::SysV => &SYSV_FP_REGS,
            TargetAbi::Win64 => &WIN64_FP_REGS,
        }
    }

    /// 32-bit alias of a GP parameter register (for `movl` immediates).
    fn gp_reg32(self, index: usize) -> &'static str {
        const SYSV: [&str; 6] = ["%edi", "%esi", "%edx", "%ecx", "%r8d", "%r9d"];
        const WIN64: [&str; 4] = ["%ecx", "%edx", "%r8d", "%r9d"];
        match self {
            TargetAbi::SysV => SYSV[index],
            TargetAbi::Win64 => WIN64[index],
        }
    }

    /// Shadow space reserved below `rsp` for every call.
    fn shadow_bytes(self) -> usize {
        match self {
            TargetAbi::SysV => 0,
            TargetAbi::Win64 => 32,
        }
    }

    /// Offset from `rbp` of the first stack argument (after `push rbp`).
    fn stack_arg_offset(self) -> usize {
        match self {
            TargetAbi::SysV => 16,
            TargetAbi::Win64 => 48,
        }
    }

    /// Win64 makes `rdi`/`rsi` nonvolatile; the prologue saves them to frame
    /// slots so the emitter may keep using them as scratch registers.
    fn saves_nonvolatile(self) -> bool {
        matches!(self, TargetAbi::Win64)
    }

    /// Win64 needs `__chkstk`-style stack probes for frames larger than one
    /// page (v0.5 M23D seventh slice). System V relies on the kernel growing
    /// the stack and keeps its existing bytes unchanged.
    fn probes_stack(self) -> bool {
        matches!(self, TargetAbi::Win64)
    }
}

/// Page size used by the Win64 stack-probe loop.
const STACK_PROBE_PAGE: usize = 4096;

/// Emit a `__chkstk`-style probe loop for a Win64 frame larger than one page.
///
/// The loop touches one page at a time from just below `rsp` downwards, so the
/// OS commits each stack guard page in turn before the function's first write.
/// It only clobbers `%r11` (caller-saved, not a parameter register) and leaves
/// `rsp` unchanged until the single `subq $frame, %rsp`, keeping the `.pdata`
/// unwind shape intact. The bootstrap mirror lives in
/// `compiler-tess/src/130_asm.tess` and must stay byte-identical.
fn emit_stack_probe(out: &mut String, frame: usize, symbol: &str) {
    writeln!(out, "\tmovq $-{}, %r11", STACK_PROBE_PAGE).ok();
    writeln!(out, ".L{}_probe:", symbol).ok();
    out.push_str("\ttestq (%rsp, %r11), %r11\n");
    writeln!(out, "\tsubq ${}, %r11", STACK_PROBE_PAGE).ok();
    // Continue while the next probe offset still exceeds the frame bottom:
    // after `subq`, reaching `-(frame + page)` means the page containing
    // `rsp - frame` has been touched. The previous `-frame` bound skipped
    // that last page whenever `rsp` sat low in its page and the frame was
    // not page-aligned (v0.6.16).
    writeln!(out, "\tcmpq $-{}, %r11", frame + STACK_PROBE_PAGE).ok();
    writeln!(out, "\tjg .L{}_probe", symbol).ok();
}

/// Which entry wrapper to emit after lowering the MIR functions.
enum Wrapper {
    /// Ordinary executable: `main` calls `tess_fn_main`.
    Main,
    /// Library/module unit with no entry point (`tessrc build-runtime`).
    None,
    /// Test executable: `main` dispatches `argv[1]` to `tess_test_<n>`.
    Tests(usize),
}

/// Emit a complete assembly unit for `program` without panic instrumentation.
///
/// Synthetic/lowered fixtures that have no real file on disk use this entry
/// point; the CLI always uses [`emit_program_with_source`] so panic reports
/// carry a file/line and a Tess stack.
pub fn emit_program(program: &MirProgram, json_errors: bool) -> Result<String, String> {
    emit_program_impl(program, json_errors, false, false, Wrapper::Main, None)
}

/// Emit a complete assembly unit with panic instrumentation (v0.5 M24 fourth
/// slice): the source file's base name is embedded as a C string and every
/// function pushes/pops a Tess stack frame.
pub fn emit_program_with_source(
    program: &MirProgram,
    json_errors: bool,
    source_file: &str,
) -> Result<String, String> {
    emit_program_impl(
        program,
        json_errors,
        false,
        true,
        Wrapper::Main,
        Some(source_file),
    )
}

/// Emit a program unit with `.file`/`.loc` directives for DWARF (v0.5 M22E).
pub fn emit_program_debug(
    program: &MirProgram,
    json_errors: bool,
    source_file: &str,
) -> Result<String, String> {
    emit_program_impl(
        program,
        json_errors,
        true,
        true,
        Wrapper::Main,
        Some(source_file),
    )
}

/// Emit a library/module assembly unit (no `main` entry point or wrapper).
/// Used by `tessrc build-runtime` (M21A). Panic instrumentation is disabled so
/// runtime helpers such as `tess_frame_push` never recurse into themselves.
pub fn emit_module(program: &MirProgram, json_errors: bool) -> Result<String, String> {
    emit_program_impl(program, json_errors, false, false, Wrapper::None, None)
}

/// Emit a `tessrc test` executable (v0.5 M22C): the `test_count`
/// `tess_test_<index>` functions are selected through `tess_test_index`.
/// No `main` function is required in the source for test files.
pub fn emit_test_program(
    program: &MirProgram,
    json_errors: bool,
    test_count: usize,
) -> Result<String, String> {
    emit_program_impl(
        program,
        json_errors,
        false,
        false,
        Wrapper::Tests(test_count),
        None,
    )
}

/// Emit a `tessrc test` executable with panic instrumentation.
pub fn emit_test_program_with_source(
    program: &MirProgram,
    json_errors: bool,
    test_count: usize,
    source_file: &str,
) -> Result<String, String> {
    emit_program_impl(
        program,
        json_errors,
        false,
        true,
        Wrapper::Tests(test_count),
        Some(source_file),
    )
}

/// Emit a test executable with `.file`/`.loc` directives (v0.5 M22E).
pub fn emit_test_program_debug(
    program: &MirProgram,
    json_errors: bool,
    test_count: usize,
    source_file: &str,
) -> Result<String, String> {
    emit_program_impl(
        program,
        json_errors,
        true,
        true,
        Wrapper::Tests(test_count),
        Some(source_file),
    )
}

fn emit_program_impl(
    program: &MirProgram,
    json_errors: bool,
    debug: bool,
    instrumented: bool,
    wrapper: Wrapper,
    source_file: Option<&str>,
) -> Result<String, String> {
    validate_target(&program.target)?;
    let abi = TargetAbi::for_target(&program.target);
    let mut result_main = false;
    if matches!(wrapper, Wrapper::Main) {
        let Some(main) = program
            .functions
            .iter()
            .find(|function| function.symbol == "tess_fn_main")
        else {
            return Err("E3001: missing `main` function".to_string());
        };
        if !main.params.is_empty() {
            return Err(
                "E4008: `main` signatures with parameters are not supported by the MIR backend"
                    .to_string(),
            );
        }
        match &main.ret {
            MirTy::Unit => {}
            MirTy::Ptr(inner)
                if matches!(inner.as_ref(), MirTy::Enum(name) if name.starts_with("Result<")) =>
            {
                result_main = true;
            }
            other => {
                return Err(format!(
                    "E4008: the MIR backend supports `main` returning `Unit` or `Result<Unit, Error>`, found `{other}`"
                ))
            }
        }
    }

    let display_file = if instrumented {
        source_file.map(crate::debug::display_file)
    } else {
        None
    };
    let instrumented = display_file.is_some();
    let mut functions: Vec<&MirFunction> = program.functions.iter().collect();
    functions.sort_by(|left, right| left.symbol.cmp(&right.symbol));
    let strings = collect_strings(program);
    let mut out = String::new();
    if debug {
        if let Some(file) = &display_file {
            writeln!(out, "\t.file 1 \"{}\"", escape_debug_path(file)).ok();
        }
    }
    out.push_str("\t.text\n");
    emit_strings(&mut out, &strings);
    emit_globals(&mut out, program, &strings)?;
    if let Some(file) = &display_file {
        // Panic reports need C strings (NUL-terminated) for the logical file
        // name and each function's display name (v0.5 M24 fourth slice).
        out.push_str("\t.section .rodata\n");
        emit_c_string(&mut out, ".Ltess_srcfile", file);
        for (index, function) in functions.iter().enumerate() {
            emit_c_string(
                &mut out,
                &format!(".Ltess_frame{index}"),
                &frame_display_name(&function.symbol),
            );
        }
    }
    out.push_str("\t.text\n");

    for (index, function) in functions.iter().enumerate() {
        FnEmitter::new(
            function,
            &strings,
            debug,
            instrumented,
            format!(".Ltess_frame{index}"),
            abi,
        )?
        .emit(&mut out)?;
    }

    match wrapper {
        Wrapper::Main => emit_main_wrapper(&mut out, json_errors, result_main, abi),
        Wrapper::None => {}
        Wrapper::Tests(count) => emit_test_wrapper(&mut out, json_errors, count, abi),
    }
    out.push_str("\t.section .note.GNU-stack,\"\",@progbits\n");
    Ok(out)
}

fn validate_target(target: &str) -> Result<(), String> {
    if !target.contains("x86_64") {
        return Err(format!(
            "E4020: unsupported target `{target}`; the MIR backend currently supports x86-64 only"
        ));
    }
    if target.contains("windows") && !target.contains("pc-windows-msvc") {
        return Err(format!(
            "E4020: unsupported Windows target `{target}`; the MIR backend supports `x86_64-pc-windows-msvc`"
        ));
    }
    Ok(())
}

fn collect_strings(program: &MirProgram) -> BTreeMap<String, usize> {
    let mut texts: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for function in &program.functions {
        for block in &function.blocks {
            for instr in &block.instrs {
                if let MirInstr::Const {
                    value: Const::Str(text),
                    ..
                } = instr
                {
                    texts.insert(text.clone());
                }
            }
        }
    }
    for global in &program.globals {
        if let Const::Str(text) = &global.init {
            texts.insert(text.clone());
        }
    }
    texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| (text, index))
        .collect()
}

fn emit_strings(out: &mut String, strings: &BTreeMap<String, usize>) {
    if strings.is_empty() {
        return;
    }
    out.push_str("\t.section .rodata\n");
    for (text, index) in strings {
        writeln!(out, ".Ltess_strdata{index}:").ok();
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            out.push_str("\t.byte 0\n");
        } else {
            out.push_str("\t.byte ");
            for (position, byte) in bytes.iter().enumerate() {
                if position > 0 {
                    out.push_str(", ");
                }
                write!(out, "{byte}").ok();
            }
            out.push('\n');
        }
    }
    out.push_str("\t.data\n");
    for (text, index) in strings {
        writeln!(out, "\t.p2align 3\n.Ltess_str{index}:").ok();
        writeln!(out, "\t.quad {IMMORTAL_STR_RC}").ok();
        writeln!(out, "\t.quad {}", text.len()).ok();
        writeln!(out, "\t.quad .Ltess_strdata{index}").ok();
    }
}

fn emit_globals(
    out: &mut String,
    program: &MirProgram,
    strings: &BTreeMap<String, usize>,
) -> Result<(), String> {
    if program.globals.is_empty() {
        return Ok(());
    }
    out.push_str("\t.data\n");
    let mut globals: Vec<&MirGlobal> = program.globals.iter().collect();
    globals.sort_by(|left, right| left.symbol.cmp(&right.symbol));
    for global in globals {
        let symbol = sanitize_symbol(&global.symbol)?;
        writeln!(out, "\t.p2align 3").ok();
        if global.export {
            writeln!(out, "\t.globl {symbol}").ok();
        }
        writeln!(out, "{symbol}:").ok();
        match &global.init {
            Const::Int(value) => writeln!(out, "\t.quad {value}").ok(),
            Const::UInt(value) => writeln!(out, "\t.quad 0x{value:016x}").ok(),
            Const::Float32(bits) => writeln!(out, "\t.quad {bits}").ok(),
            Const::Float64(bits) => writeln!(out, "\t.quad 0x{bits:016x}").ok(),
            Const::Bool(value) => writeln!(out, "\t.quad {}", u8::from(*value)).ok(),
            Const::Char(value) => writeln!(out, "\t.quad {}", *value as u32).ok(),
            Const::Str(text) => {
                let index = strings
                    .get(text)
                    .ok_or_else(|| format!("internal: missing string literal {text:?}"))?;
                writeln!(out, "\t.quad .Ltess_str{index}").ok()
            }
            Const::Unit => writeln!(out, "\t.quad 0").ok(),
        };
    }
    Ok(())
}

/// Emit a NUL-terminated C string in the current `.rodata` section.
fn emit_c_string(out: &mut String, label: &str, text: &str) {
    writeln!(out, "{label}:").ok();
    let bytes = text.as_bytes();
    out.push_str("\t.byte ");
    for (position, byte) in bytes.iter().enumerate() {
        if position > 0 {
            out.push_str(", ");
        }
        write!(out, "{byte}").ok();
    }
    if !bytes.is_empty() {
        out.push_str(", ");
    }
    out.push_str("0\n");
}

/// Tess stack-frame display name derived from the MIR symbol.
///
/// Mirrors the bootstrap `130_asm.tess` helper so both backends emit the same
/// `.rodata` bytes: `tess_fn_outer__I64` -> `outer`,
/// `tess_m_Counter_inc` -> `Counter.inc`, other symbols unchanged.
fn frame_display_name(symbol: &str) -> String {
    if let Some(rest) = symbol.strip_prefix("tess_fn_") {
        return rest.split("__").next().unwrap_or(rest).to_string();
    }
    if let Some(rest) = symbol.strip_prefix("tess_m_") {
        if let Some((ty, method)) = rest.rsplit_once('_') {
            return format!("{ty}.{method}");
        }
        return rest.to_string();
    }
    symbol.to_string()
}

fn emit_main_wrapper(out: &mut String, json_errors: bool, result_main: bool, abi: TargetAbi) {
    let gp = abi.gp_regs()[0];
    let gp32 = abi.gp_reg32(0);
    // SysV needs 16 bytes of locals; Win64 reserves the same 16 bytes plus the
    // 32-byte shadow area every call requires.
    let frame = if abi == TargetAbi::Win64 { 48 } else { 16 };
    out.push_str("\t.text\n");
    out.push_str("\t.globl main\n\t.type main, @function\nmain:\n");
    out.push_str("\tpushq %rbp\n\tmovq %rsp, %rbp\n");
    writeln!(out, "\tsubq ${frame}, %rsp").ok();
    // `argc`/`argv` are already in place per the target ABI (SysV `edi`/`rsi`,
    // Win64 `ecx`/`rdx`); `tess_set_args` consumes them implicitly.
    out.push_str("\tcall tess_set_args\n");
    if json_errors {
        writeln!(out, "\tmovl $1, {gp32}\n\tcall tess_set_json_errors").ok();
    }
    out.push_str("\tcall tess_fn_main\n");
    if result_main {
        // `Result<Unit, Error>` main: tag 0 exits 0; tag 1 prints
        // `error: <message>` on stderr and exits 1 (grammar §6).
        out.push_str("\tmovq %rax, -8(%rbp)\n");
        out.push_str("\ttestq %rax, %rax\n\tje .Ltess_main_error\n");
        out.push_str("\tmovq (%rax), %rcx\n\ttestq %rcx, %rcx\n\tjne .Ltess_main_error\n");
        writeln!(out, "\txorl {gp32}, {gp32}\n\tcall tess_exit").ok();
        out.push_str(".Ltess_main_error:\n");
        out.push_str("\tmovq -8(%rbp), %rax\n\ttestq %rax, %rax\n\tje .Ltess_main_exit1\n");
        out.push_str("\tmovq 8(%rax), %rax\n\ttestq %rax, %rax\n\tje .Ltess_main_exit1\n");
        writeln!(out, "\tmovq 8(%rax), {gp}\n\tcall tess_report_error").ok();
        out.push_str(".Ltess_main_exit1:\n");
        writeln!(out, "\tmovl $1, {gp32}\n\tcall tess_exit").ok();
    } else {
        writeln!(out, "\txorl {gp32}, {gp32}\n\tcall tess_exit").ok();
    }
    out.push_str("\tleave\n\tret\n");
}

/// `tessrc test` entry wrapper (v0.5 M22C).
///
/// `argc`/`argv` are saved before calling `tess_set_args` because the C ABI does
/// not preserve `rdi`/`rsi` across that call. `tess_test_index` reads
/// `argv[1]`; the selected `tess_test_<n>` runs in its own process, and an
/// out-of-range/missing selector exits 2 (never a silent pass).
fn emit_test_wrapper(out: &mut String, json_errors: bool, test_count: usize, abi: TargetAbi) {
    let gp32 = abi.gp_reg32(0);
    let argc_reg = abi.gp_reg32(0);
    let argv_reg = abi.gp_regs()[1];
    let frame = if abi == TargetAbi::Win64 { 48 } else { 16 };
    out.push_str("\t.text\n");
    out.push_str("\t.globl main\n\t.type main, @function\nmain:\n");
    out.push_str("\tpushq %rbp\n\tmovq %rsp, %rbp\n");
    writeln!(out, "\tsubq ${frame}, %rsp").ok();
    writeln!(
        out,
        "\tmovl {argc_reg}, -4(%rbp)\n\tmovq {argv_reg}, -16(%rbp)"
    )
    .ok();
    out.push_str("\tcall tess_set_args\n");
    if json_errors {
        writeln!(out, "\tmovl $1, {gp32}\n\tcall tess_set_json_errors").ok();
    }
    writeln!(
        out,
        "\tmovl -4(%rbp), {argc_reg}\n\tmovq -16(%rbp), {argv_reg}\n\tcall tess_test_index"
    )
    .ok();
    for index in 0..test_count {
        writeln!(out, "\tcmpq ${index}, %rax\n\tje .Ltess_test_case{index}").ok();
    }
    writeln!(out, "\tmovl $2, {gp32}\n\tcall tess_exit").ok();
    for index in 0..test_count {
        writeln!(
            out,
            ".Ltess_test_case{index}:\n\tcall tess_test_{index}\n\txorl {gp32}, {gp32}\n\tcall tess_exit"
        )
        .ok();
    }
    out.push_str("\tleave\n\tret\n");
}

/// Map a MIR symbol onto a valid assembler identifier. Cross-module lowering
/// uses `tess_fn_<module>::<name>`, which GNU `as` cannot parse; `::` and any
/// other punctuation become `_`. Definitions and references are sanitized by
/// the same rule, so calls still resolve.
fn escape_debug_path(path: &str) -> String {
    path.chars()
        .flat_map(|ch| match ch {
            '\\' => "\\\\".chars().collect::<Vec<_>>(),
            '"' => "\\\"".chars().collect(),
            _ => vec![ch],
        })
        .collect()
}

fn sanitize_symbol(symbol: &str) -> Result<String, String> {
    if symbol.is_empty() {
        return Err("E4008: empty symbol in MIR".to_string());
    }
    Ok(symbol
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '$') {
                ch
            } else {
                '_'
            }
        })
        .collect())
}

fn align16(value: usize) -> usize {
    (value + 15) & !15
}

/// DWARF base type encodings used by `.tessdbgvar` (v0.5 M22V).
const DW_ATE_ADDRESS: u8 = 0x01;
const DW_ATE_BOOLEAN: u8 = 0x02;
const DW_ATE_FLOAT: u8 = 0x04;
const DW_ATE_SIGNED: u8 = 0x05;
const DW_ATE_UNSIGNED: u8 = 0x07;
const DW_ATE_UNSIGNED_CHAR: u8 = 0x08;

/// Only names that survive the whitespace-separated `.tessdbgvar` syntax are
/// exposed to DWARF.
fn debuggable_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_whitespace)
}

/// Map a MIR type to `(type label, slot size, DWARF encoding)`.
///
/// Scalar slots carry their exact width; pointers, strings, arrays, structs
/// and enums are represented as opaque 8-byte pointer-like slots, which is
/// what the MIR backend stores in the frame.
fn debug_type(ty: &MirTy) -> (String, u64, u8) {
    let scalar = |label: &str, size: u64, encoding: u8| (label.to_string(), size, encoding);
    match ty {
        MirTy::Unit => scalar("unit", 1, DW_ATE_UNSIGNED),
        MirTy::Bool => scalar("bool", 1, DW_ATE_BOOLEAN),
        MirTy::Char => scalar("char", 4, DW_ATE_UNSIGNED_CHAR),
        MirTy::I8 => scalar("i8", 1, DW_ATE_SIGNED),
        MirTy::I16 => scalar("i16", 2, DW_ATE_SIGNED),
        MirTy::I32 => scalar("i32", 4, DW_ATE_SIGNED),
        MirTy::I64 => scalar("i64", 8, DW_ATE_SIGNED),
        MirTy::U8 => scalar("u8", 1, DW_ATE_UNSIGNED),
        MirTy::U16 => scalar("u16", 2, DW_ATE_UNSIGNED),
        MirTy::U32 => scalar("u32", 4, DW_ATE_UNSIGNED),
        MirTy::U64 => scalar("u64", 8, DW_ATE_UNSIGNED),
        MirTy::F32 => scalar("f32", 4, DW_ATE_FLOAT),
        MirTy::F64 => scalar("f64", 8, DW_ATE_FLOAT),
        other => (sanitize_type_label(&other.to_string()), 8, DW_ATE_ADDRESS),
    }
}

/// Keep `.tessdbgvar` type labels single-token and deterministic.
fn sanitize_type_label(label: &str) -> String {
    label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

struct FnEmitter<'a> {
    function: &'a MirFunction,
    symbol: String,
    strings: &'a BTreeMap<String, usize>,
    types: HashMap<VReg, MirTy>,
    reg_count: u32,
    local_count: usize,
    unique: usize,
    epilogue: String,
    /// Emit `.loc` directives from `MirInstr::SourceLoc` (v0.5 M22E).
    debug: bool,
    /// Maintain the panic location/frame state inline (v0.5 M24 fourth slice).
    instrumented: bool,
    /// `.rodata` label with this function's C-string display name.
    frame_label: String,
    /// Declared line pushed with the Tess frame.
    frame_line: u32,
    /// Most recent `SourceLoc`, used for panic reports.
    current_loc: Option<(u32, u32)>,
    /// Target calling convention (v0.5 M22M adds Win64).
    abi: TargetAbi,
    /// `(block, instruction) -> [(slot, is_start)]` for `.tessdbgscope`
    /// markers (v0.5 M22W). Sorted by slot then start flag for determinism.
    scope_marks: BTreeMap<(BlockId, u32), Vec<(SlotId, bool)>>,
}

impl<'a> FnEmitter<'a> {
    fn new(
        function: &'a MirFunction,
        strings: &'a BTreeMap<String, usize>,
        debug: bool,
        instrumented: bool,
        frame_label: String,
        abi: TargetAbi,
    ) -> Result<Self, String> {
        let symbol = sanitize_symbol(&function.symbol)?;
        let mut types: HashMap<VReg, MirTy> = HashMap::new();
        let mut max_reg: Option<VReg> = None;
        for param in &function.params {
            types.insert(param.reg, param.ty.clone());
            max_reg = Some(max_reg.map_or(param.reg, |current| current.max(param.reg)));
        }
        for block in &function.blocks {
            for instr in &block.instrs {
                if let Some((reg, ty)) = instr.dst() {
                    types.insert(reg, ty);
                    // A definition must count even when its result is never
                    // used (for example a trailing `const unit`). Otherwise
                    // `reg_count` under-counts and the last VReg's frame slot
                    // collides with local slot 0.
                    max_reg = Some(max_reg.map_or(reg, |current| current.max(reg)));
                }
                for reg in instr.uses() {
                    max_reg = Some(max_reg.map_or(reg, |current| current.max(reg)));
                }
            }
            for reg in block.terminator.uses() {
                max_reg = Some(max_reg.map_or(reg, |current| current.max(reg)));
            }
        }
        let reg_count = max_reg.map_or(0, |reg| reg + 1);
        let mut scope_marks: BTreeMap<(BlockId, u32), Vec<(SlotId, bool)>> = BTreeMap::new();
        if debug {
            for local in &function.locals {
                let Some(scope) = local.scope else {
                    continue;
                };
                if !local.debug || !debuggable_name(&local.name) {
                    continue;
                }
                scope_marks
                    .entry((scope.start_block, scope.start_instr))
                    .or_default()
                    .push((local.slot, true));
                scope_marks
                    .entry((scope.end_block, scope.end_instr))
                    .or_default()
                    .push((local.slot, false));
            }
            for marks in scope_marks.values_mut() {
                marks.sort_by_key(|(slot, start)| (*slot, !*start));
            }
        }
        Ok(Self {
            function,
            symbol,
            strings,
            types,
            reg_count,
            local_count: function.locals.len(),
            unique: 0,
            epilogue: String::new(),
            debug,
            instrumented,
            frame_label,
            frame_line: function.span.start.line,
            current_loc: None,
            abi,
            scope_marks,
        })
    }

    /// Frame bytes reserved below the virtual-register slots for Win64's
    /// nonvolatile `rdi`/`rsi` (v0.5 M22M).
    fn saved_bytes(&self) -> usize {
        if self.abi.saves_nonvolatile() {
            16
        } else {
            0
        }
    }

    fn slot(&self, reg: VReg) -> String {
        format!("-{}(%rbp)", self.saved_bytes() + 8 * (reg as usize + 1))
    }

    fn local(&self, slot: SlotId) -> String {
        format!(
            "-{}(%rbp)",
            self.saved_bytes() + 8 * (self.reg_count as usize + slot as usize + 1)
        )
    }

    fn fresh(&mut self, label: &str) -> String {
        self.unique += 1;
        format!(".L{}_{}_{}", self.symbol, label, self.unique)
    }

    /// `tess_set_loc(<file>, line, column)` for the current statement (v0.5
    /// M24 fourth slice). No-op for uninstrumented modules.
    fn emit_set_loc(&self, out: &mut String) {
        if !self.instrumented {
            return;
        }
        let Some((line, column)) = self.current_loc else {
            return;
        };
        // The panic state lives in the platform shim's exported `.data`
        // block. Writing it inline avoids calls in function prologues, which
        // are not safe in the Win64 self-hosted backend (v0.5 M24 fourth
        // slice).
        out.push_str("\tleaq tess_panic_state_area(%rip), %rax\n");
        out.push_str("\tleaq .Ltess_srcfile(%rip), %rcx\n");
        out.push_str("\tmovq %rcx, (%rax)\n");
        writeln!(out, "\tmovl ${line}, %ecx").ok();
        out.push_str("\tmovq %rcx, 8(%rax)\n");
        writeln!(out, "\tmovl ${column}, %ecx").ok();
        out.push_str("\tmovq %rcx, 16(%rax)\n");
    }

    /// Push this function's Tess stack frame at entry, inline.
    fn emit_frame_push(&mut self, out: &mut String) {
        if !self.instrumented {
            return;
        }
        let skip = self.fresh("frame_push");
        out.push_str("\tleaq tess_panic_state_area(%rip), %rax\n");
        out.push_str("\tmovq 32(%rax), %rcx\n");
        out.push_str("\tcmpq $64, %rcx\n");
        writeln!(out, "\tjae {skip}").ok();
        out.push_str("\tleaq tess_panic_frame_names(%rip), %rdx\n");
        writeln!(out, "\tleaq {}(%rip), %r8", self.frame_label).ok();
        out.push_str("\tmovq %r8, (%rdx, %rcx, 8)\n");
        out.push_str("\tleaq tess_panic_frame_lines(%rip), %rdx\n");
        writeln!(out, "\tmovl ${}, %r8d", self.frame_line).ok();
        out.push_str("\tmovq %r8, (%rdx, %rcx, 8)\n");
        out.push_str("\taddq $1, %rcx\n");
        out.push_str("\tmovq %rcx, 32(%rax)\n");
        writeln!(out, "{skip}:").ok();
    }

    /// Pop the frame on a normal return, inline (panics exit the process).
    fn emit_frame_pop(&mut self, out: &mut String) {
        if !self.instrumented {
            return;
        }
        let skip = self.fresh("frame_pop");
        out.push_str("\tleaq tess_panic_state_area(%rip), %rax\n");
        out.push_str("\tmovq 32(%rax), %rcx\n");
        out.push_str("\ttestq %rcx, %rcx\n");
        writeln!(out, "\tje {skip}").ok();
        out.push_str("\tsubq $1, %rcx\n");
        out.push_str("\tmovq %rcx, 32(%rax)\n");
        writeln!(out, "{skip}:").ok();
    }

    fn emit(&mut self, out: &mut String) -> Result<(), String> {
        let frame = align16(self.saved_bytes() + 8 * (self.reg_count as usize + self.local_count));
        self.epilogue = format!(".L{}_ret", self.symbol);
        writeln!(out, "\t.type {}, @function", self.symbol).ok();
        if self.function.export {
            writeln!(out, "\t.globl {}", self.symbol).ok();
        }
        writeln!(out, "{}:", self.symbol).ok();
        out.push_str("\tpushq %rbp\n\tmovq %rsp, %rbp\n");
        if frame > 0 {
            if self.abi.probes_stack() && frame > STACK_PROBE_PAGE {
                emit_stack_probe(out, frame, &self.symbol);
            }
            writeln!(out, "\tsubq ${frame}, %rsp").ok();
        }
        if self.abi.saves_nonvolatile() {
            // Win64: `rdi`/`rsi` are nonvolatile, but the emitter uses them as
            // scratch registers. Save them into the frame (not via `push`) so
            // the `push rbp; mov rbp, rsp; sub rsp, N` unwind shape stays
            // intact for `.pdata`.
            out.push_str("\tmovq %rdi, -8(%rbp)\n\tmovq %rsi, -16(%rbp)\n");
        }
        self.emit_param_stores(out)?;
        self.emit_frame_push(out);
        if self.debug {
            self.emit_debug_vars(out);
        }

        for block in &self.function.blocks {
            writeln!(out, ".L{}_bb{}:", self.symbol, block.label).ok();
            for (index, instr) in block.instrs.iter().enumerate() {
                self.emit_scope_marks(out, block.label, index as u32);
                self.emit_instr(out, instr)?;
            }
            self.emit_scope_marks(out, block.label, block.instrs.len() as u32);
            self.emit_terminator(out, &block.terminator)?;
        }

        writeln!(out, "{}:", self.epilogue).ok();
        if self.abi.saves_nonvolatile() {
            out.push_str("\tmovq -8(%rbp), %rdi\n\tmovq -16(%rbp), %rsi\n");
        }
        out.push_str("\tleave\n\tret\n");
        Ok(())
    }

    /// Emit `.tessdbgscope <function> <slot> <s|e>` at a lexical scope
    /// boundary (v0.5 M22W); the assembler resolves it to a section offset.
    fn emit_scope_marks(&self, out: &mut String, block: BlockId, instr: u32) {
        let Some(marks) = self.scope_marks.get(&(block, instr)) else {
            return;
        };
        for (slot, start) in marks {
            writeln!(
                out,
                "\t.tessdbgscope {} {} {}",
                self.symbol,
                slot,
                if *start { "s" } else { "e" }
            )
            .ok();
        }
    }

    /// Emit `.tessdbgvar` records for parameters and source-level locals
    /// (v0.5 M22V). Internal lowering temporaries are skipped: parameters are
    /// described from `MirParam` and only `MirLocal::debug` slots are listed.
    fn emit_debug_vars(&self, out: &mut String) {
        for param in &self.function.params {
            if !debuggable_name(&param.name) {
                continue;
            }
            let offset = self.saved_bytes() + 8 * (param.reg as usize + 1);
            let (label, size, encoding) = debug_type(&param.ty);
            writeln!(
                out,
                "\t.tessdbgvar {} p {} {} {} {} {}",
                self.symbol, offset, size, encoding, label, param.name
            )
            .ok();
        }
        for local in &self.function.locals {
            if !local.debug || !debuggable_name(&local.name) {
                continue;
            }
            let offset =
                self.saved_bytes() + 8 * (self.reg_count as usize + local.slot as usize + 1);
            let (label, size, encoding) = debug_type(&local.ty);
            writeln!(
                out,
                "\t.tessdbgvar {} v {} {} {} {} {} {}",
                self.symbol, offset, size, encoding, label, local.name, local.slot
            )
            .ok();
        }
    }

    fn emit_param_stores(&mut self, out: &mut String) -> Result<(), String> {
        let mut gp_used = 0usize;
        let mut fp_used = 0usize;
        let mut stack_index = 0usize;
        let gp_regs = self.abi.gp_regs();
        let fp_regs = self.abi.fp_regs();
        let stack_arg_offset = self.abi.stack_arg_offset();
        for param in &self.function.params {
            let slot = self.slot(param.reg);
            if param.ty.is_float() {
                if fp_used < fp_regs.len() {
                    writeln!(out, "\tmovq {}, %rax", fp_regs[fp_used]).ok();
                    fp_used += 1;
                } else {
                    writeln!(
                        out,
                        "\tmovq {}(%rbp), %rax",
                        stack_arg_offset + 8 * stack_index
                    )
                    .ok();
                    stack_index += 1;
                }
            } else if gp_used < gp_regs.len() {
                writeln!(out, "\tmovq {}, %rax", gp_regs[gp_used]).ok();
                gp_used += 1;
            } else {
                writeln!(
                    out,
                    "\tmovq {}(%rbp), %rax",
                    stack_arg_offset + 8 * stack_index
                )
                .ok();
                stack_index += 1;
            }
            self.normalize(out, &param.ty);
            writeln!(out, "\tmovq %rax, {slot}").ok();
        }
        Ok(())
    }

    /// Reserve the Win64 shadow area around hand-emitted runtime calls.
    /// SysV emits nothing, so the Linux assembly stays byte-identical.
    fn shadow_open(&self, out: &mut String) {
        let shadow = self.abi.shadow_bytes();
        if shadow > 0 {
            writeln!(out, "\tsubq ${shadow}, %rsp").ok();
        }
    }

    fn shadow_close(&self, out: &mut String) {
        let shadow = self.abi.shadow_bytes();
        if shadow > 0 {
            writeln!(out, "\taddq ${shadow}, %rsp").ok();
        }
    }

    fn normalize(&self, out: &mut String, ty: &MirTy) {
        match ty {
            MirTy::I8 => out.push_str("\tmovsbq %al, %rax\n"),
            MirTy::I16 => out.push_str("\tmovswq %ax, %rax\n"),
            MirTy::I32 => out.push_str("\tmovslq %eax, %rax\n"),
            MirTy::U8 => out.push_str("\tmovzbq %al, %rax\n"),
            MirTy::U16 => out.push_str("\tmovzwq %ax, %rax\n"),
            MirTy::U32 | MirTy::Char => out.push_str("\tmovl %eax, %eax\n"),
            MirTy::Bool => out.push_str("\tandl $1, %eax\n"),
            _ => {}
        }
    }

    fn load(&self, out: &mut String, reg: VReg, target: &str) {
        writeln!(out, "\tmovq {}, {target}", self.slot(reg)).ok();
    }

    fn store(&self, out: &mut String, reg: VReg, source: &str) {
        writeln!(out, "\tmovq {source}, {}", self.slot(reg)).ok();
    }

    fn ty_of(&self, reg: VReg) -> Result<MirTy, String> {
        self.types
            .get(&reg)
            .cloned()
            .ok_or_else(|| format!("internal: no known type for v{reg}"))
    }

    fn emit_instr(&mut self, out: &mut String, instr: &MirInstr) -> Result<(), String> {
        match instr {
            MirInstr::Const { dst, ty, value } => self.emit_const(out, *dst, ty, value),
            MirInstr::Copy { dst, src, .. } => {
                self.load(out, *src, "%rax");
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::StackAddr { dst, slot, .. } => {
                writeln!(out, "\tleaq {}, %rax", self.local(*slot)).ok();
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::GlobalAddr { dst, symbol, .. } => {
                let symbol = sanitize_symbol(symbol)?;
                writeln!(out, "\tleaq {symbol}(%rip), %rax").ok();
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::Load { dst, ty, ptr } => {
                self.load(out, *ptr, "%rax");
                match ty {
                    MirTy::I8 => out.push_str("\tmovsbq (%rax), %rax\n"),
                    MirTy::U8 | MirTy::Bool => out.push_str("\tmovzbq (%rax), %rax\n"),
                    MirTy::I16 => out.push_str("\tmovswq (%rax), %rax\n"),
                    MirTy::U16 => out.push_str("\tmovzwq (%rax), %rax\n"),
                    MirTy::I32 => out.push_str("\tmovslq (%rax), %rax\n"),
                    MirTy::U32 | MirTy::Char => out.push_str("\tmovl (%rax), %eax\n"),
                    _ => out.push_str("\tmovq (%rax), %rax\n"),
                }
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::Store { ty, ptr, value } => {
                self.load(out, *value, "%rax");
                self.load(out, *ptr, "%rcx");
                match ty {
                    MirTy::I8 | MirTy::U8 | MirTy::Bool => out.push_str("\tmovb %al, (%rcx)\n"),
                    MirTy::I16 | MirTy::U16 => out.push_str("\tmovw %ax, (%rcx)\n"),
                    MirTy::I32 | MirTy::U32 | MirTy::Char => out.push_str("\tmovl %eax, (%rcx)\n"),
                    _ => out.push_str("\tmovq %rax, (%rcx)\n"),
                }
                Ok(())
            }
            MirInstr::PtrOffset {
                dst, base, offset, ..
            } => {
                self.load(out, *base, "%rax");
                writeln!(out, "\tleaq {offset}(%rax), %rax").ok();
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::Binary {
                dst,
                ty,
                op,
                lhs,
                rhs,
                checked,
            } => self.emit_binary(out, *dst, ty, *op, *lhs, *rhs, *checked),
            MirInstr::Unary { dst, ty, op, value } => self.emit_unary(out, *dst, ty, *op, *value),
            MirInstr::Compare {
                dst,
                ty,
                pred,
                lhs,
                rhs,
            } => self.emit_compare(out, *dst, ty, *pred, *lhs, *rhs),
            MirInstr::Cast {
                dst,
                from,
                to,
                kind,
                value,
            } => self.emit_cast(out, *dst, from, to, *kind, *value),
            MirInstr::Call {
                dst,
                symbol,
                args,
                ret,
            } => self.emit_call(out, symbol, args, *dst, ret, None),
            MirInstr::CallIndirect {
                dst,
                callee,
                args,
                params,
                ret,
            } => {
                let arg_types: Vec<MirTy> = params.clone();
                self.emit_call_typed(out, None, args, &arg_types, *dst, ret, Some(*callee))
            }
            MirInstr::StructNew { dst, fields, .. } => {
                let bytes = 8 * fields.len().max(1);
                self.shadow_open(out);
                writeln!(
                    out,
                    "\tmovq ${bytes}, {}\n\tcall tess_mir_alloc",
                    self.abi.gp_regs()[0]
                )
                .ok();
                self.shadow_close(out);
                out.push_str("\tmovq %rax, %r11\n");
                for (index, field) in fields.iter().enumerate() {
                    writeln!(out, "\tmovq {}, %rcx", self.slot(*field)).ok();
                    writeln!(out, "\tmovq %rcx, {}(%r11)", index * 8).ok();
                }
                self.store(out, *dst, "%r11");
                Ok(())
            }
            MirInstr::FieldGet {
                dst, base, offset, ..
            } => {
                self.load(out, *base, "%rax");
                writeln!(out, "\tmovq {offset}(%rax), %rax").ok();
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::FieldSet {
                base,
                offset,
                value,
                ..
            } => {
                self.load(out, *base, "%rax");
                self.load(out, *value, "%rcx");
                writeln!(out, "\tmovq %rcx, {offset}(%rax)").ok();
                Ok(())
            }
            MirInstr::EnumNew {
                dst, tag, payload, ..
            } => {
                let bytes = 8 * (payload.len() + 1);
                self.shadow_open(out);
                writeln!(
                    out,
                    "\tmovq ${bytes}, {}\n\tcall tess_mir_alloc",
                    self.abi.gp_regs()[0]
                )
                .ok();
                self.shadow_close(out);
                out.push_str("\tmovq %rax, %r11\n");
                writeln!(out, "\tmovq ${tag}, (%r11)").ok();
                for (index, value) in payload.iter().enumerate() {
                    writeln!(out, "\tmovq {}, %rcx", self.slot(*value)).ok();
                    writeln!(out, "\tmovq %rcx, {}(%r11)", 8 * (index + 1)).ok();
                }
                self.store(out, *dst, "%r11");
                Ok(())
            }
            MirInstr::EnumTag { dst, value, .. } => {
                self.load(out, *value, "%rax");
                out.push_str("\tmovq (%rax), %rax\n");
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::EnumPayload {
                dst, value, index, ..
            } => {
                self.load(out, *value, "%rax");
                writeln!(out, "\tmovq {}(%rax), %rax", 8 * (index + 1)).ok();
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::ArrayNew { dst, ty, elems } => {
                let kind = elem_kind(ty);
                let gp = self.abi.gp_regs();
                self.shadow_open(out);
                writeln!(
                    out,
                    "\tmovq ${}, {}\n\tmovq $8, {}\n\tmovl ${}, {}\n\tcall tess_mir_array_new",
                    elems.len(),
                    gp[0],
                    gp[1],
                    kind,
                    self.abi.gp_reg32(2)
                )
                .ok();
                self.shadow_close(out);
                self.store(out, *dst, "%rax");
                out.push_str("\tmovq 8(%rax), %r11\n");
                for (index, elem) in elems.iter().enumerate() {
                    writeln!(out, "\tmovq {}, %rcx", self.slot(*elem)).ok();
                    writeln!(out, "\tmovq %rcx, {}(%r11)", index * 8).ok();
                }
                Ok(())
            }
            MirInstr::ArrayLen { dst, array, .. } => {
                self.load(out, *array, "%rax");
                out.push_str("\tmovq (%rax), %rax\n");
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::ArrayGet {
                dst, array, index, ..
            } => {
                self.load(out, *array, "%rax");
                out.push_str("\tmovq (%rax), %rdx\n");
                self.load(out, *index, "%rcx");
                let ok = self.fresh("bounds");
                out.push_str("\tcmpq %rdx, %rcx\n");
                writeln!(out, "\tjb {ok}").ok();
                // `tess_set_loc` clobbers caller-saved registers, so reload
                // the array/index after recording the location.
                if self.instrumented {
                    self.emit_set_loc(out);
                    self.load(out, *array, "%rax");
                    out.push_str("\tmovq (%rax), %rdx\n");
                    self.load(out, *index, "%rcx");
                }
                writeln!(
                    out,
                    "\tmovq %rcx, {}\n\tmovq %rdx, {}\n\tcall tess_panic_bounds",
                    self.abi.gp_regs()[0],
                    self.abi.gp_regs()[1]
                )
                .ok();
                writeln!(out, "{ok}:").ok();
                out.push_str("\tmovq 8(%rax), %rax\n\tmovq (%rax, %rcx, 8), %rax\n");
                self.store(out, *dst, "%rax");
                Ok(())
            }
            MirInstr::ArraySet {
                array,
                index,
                value,
                ..
            } => {
                self.load(out, *array, "%rax");
                out.push_str("\tmovq (%rax), %rdx\n");
                self.load(out, *index, "%rcx");
                let ok = self.fresh("bounds");
                out.push_str("\tcmpq %rdx, %rcx\n");
                writeln!(out, "\tjb {ok}").ok();
                if self.instrumented {
                    self.emit_set_loc(out);
                    self.load(out, *array, "%rax");
                    out.push_str("\tmovq (%rax), %rdx\n");
                    self.load(out, *index, "%rcx");
                }
                writeln!(
                    out,
                    "\tmovq %rcx, {}\n\tmovq %rdx, {}\n\tcall tess_panic_bounds",
                    self.abi.gp_regs()[0],
                    self.abi.gp_regs()[1]
                )
                .ok();
                writeln!(out, "{ok}:").ok();
                self.load(out, *value, "%r10");
                out.push_str("\tmovq 8(%rax), %rax\n\tmovq %r10, (%rax, %rcx, 8)\n");
                Ok(())
            }
            MirInstr::MemCopy { dst, src, len } => {
                self.load(out, *dst, "%rdi");
                self.load(out, *src, "%rsi");
                self.load(out, *len, "%rcx");
                out.push_str("\trep movsb\n");
                Ok(())
            }
            MirInstr::MemSet { dst, value, len } => {
                self.load(out, *dst, "%rdi");
                self.load(out, *value, "%rax");
                self.load(out, *len, "%rcx");
                out.push_str("\trep stosb\n");
                Ok(())
            }
            MirInstr::MemMove { dst, src, len } => {
                self.load(out, *dst, "%rdi");
                self.load(out, *src, "%rsi");
                self.load(out, *len, "%rcx");
                let forward = self.fresh("memmove_fwd");
                let done = self.fresh("memmove_done");
                // `rep movsb` is forward-only: use it directly when the
                // destination does not lie above the source, otherwise copy
                // backwards with the direction flag set.
                out.push_str("\tcmpq %rsi, %rdi\n");
                writeln!(out, "\tjbe {forward}").ok();
                out.push_str(
                    "\tmovq %rdi, %rax\n\taddq %rcx, %rax\n\tsubq $1, %rax\n\tmovq %rax, %rdi\n",
                );
                out.push_str(
                    "\tmovq %rsi, %rax\n\taddq %rcx, %rax\n\tsubq $1, %rax\n\tmovq %rax, %rsi\n",
                );
                out.push_str("\tstd\n\trep movsb\n\tcld\n");
                writeln!(out, "\tjmp {done}").ok();
                writeln!(out, "{forward}:").ok();
                out.push_str("\trep movsb\n");
                writeln!(out, "{done}:").ok();
                Ok(())
            }
            MirInstr::RuntimeCall {
                dst,
                symbol,
                args,
                ret,
            } => self.emit_call(out, symbol, args, *dst, ret, None),
            MirInstr::SourceLoc { span } => {
                self.current_loc =
                    Some((span.start.line.max(1), span.start.column.max(1)));
                if self.debug {
                    writeln!(
                        out,
                        "\t.loc 1 {} {}",
                        span.start.line.max(1),
                        span.start.column.max(1)
                    )
                    .ok();
                }
                Ok(())
            }
        }
    }

    fn emit_const(
        &mut self,
        out: &mut String,
        dst: VReg,
        ty: &MirTy,
        value: &Const,
    ) -> Result<(), String> {
        match value {
            Const::Int(value) => {
                if *value == 0 {
                    out.push_str("\txorl %eax, %eax\n");
                } else if i32::try_from(*value).is_ok() {
                    writeln!(out, "\tmovq ${value}, %rax").ok();
                } else {
                    writeln!(out, "\tmovabsq ${value}, %rax").ok();
                }
            }
            Const::UInt(value) => {
                if *value == 0 {
                    out.push_str("\txorl %eax, %eax\n");
                } else if *value <= i32::MAX as u64 {
                    writeln!(out, "\tmovq ${value}, %rax").ok();
                } else {
                    writeln!(out, "\tmovabsq $0x{value:016x}, %rax").ok();
                }
            }
            Const::Float32(bits) => {
                writeln!(out, "\tmovl $0x{bits:08x}, %eax").ok();
            }
            Const::Float64(bits) => {
                writeln!(out, "\tmovabsq $0x{bits:016x}, %rax").ok();
            }
            Const::Bool(value) => {
                writeln!(out, "\tmovl ${}, %eax", u8::from(*value)).ok();
            }
            Const::Char(value) => {
                writeln!(out, "\tmovl $0x{:x}, %eax", *value as u32).ok();
            }
            Const::Str(text) => {
                let index = self
                    .strings
                    .get(text)
                    .ok_or_else(|| format!("internal: missing string literal {text:?}"))?;
                writeln!(out, "\tleaq .Ltess_str{index}(%rip), %rax").ok();
            }
            Const::Unit => {
                out.push_str("\txorl %eax, %eax\n");
            }
        }
        let _ = ty;
        self.store(out, dst, "%rax");
        Ok(())
    }

    fn emit_binary(
        &mut self,
        out: &mut String,
        dst: VReg,
        ty: &MirTy,
        op: BinOp,
        lhs: VReg,
        rhs: VReg,
        checked: bool,
    ) -> Result<(), String> {
        if ty.is_float() {
            let suffix = if matches!(ty, MirTy::F32) { "ss" } else { "sd" };
            self.load(out, lhs, "%rax");
            out.push_str("\tmovq %rax, %xmm0\n");
            self.load(out, rhs, "%rax");
            out.push_str("\tmovq %rax, %xmm1\n");
            match op {
                BinOp::Add => writeln!(out, "\tadd{suffix} %xmm1, %xmm0").ok(),
                BinOp::Sub => writeln!(out, "\tsub{suffix} %xmm1, %xmm0").ok(),
                BinOp::Mul => writeln!(out, "\tmul{suffix} %xmm1, %xmm0").ok(),
                BinOp::Div => writeln!(out, "\tdiv{suffix} %xmm1, %xmm0").ok(),
                _ => {
                    return Err(format!(
                        "E4008: floating-point operator `{}` is not supported by the MIR backend",
                        op.name()
                    ))
                }
            };
            out.push_str("\tmovq %xmm0, %rax\n");
            self.store(out, dst, "%rax");
            return Ok(());
        }

        self.load(out, lhs, "%rax");
        self.load(out, rhs, "%rcx");
        let signed = ty.is_signed();
        let narrow = ty.is_integer() && !matches!(ty, MirTy::I64 | MirTy::U64);
        match op {
            BinOp::Add => {
                out.push_str("\taddq %rcx, %rax\n");
                if checked {
                    self.emit_overflow_check(out, signed, false);
                }
            }
            BinOp::Sub => {
                out.push_str("\tsubq %rcx, %rax\n");
                if checked {
                    self.emit_overflow_check(out, signed, false);
                }
            }
            BinOp::Mul => {
                if signed {
                    out.push_str("\timulq %rcx, %rax\n");
                    if checked {
                        self.emit_overflow_check(out, true, true);
                    }
                } else {
                    out.push_str("\tmulq %rcx\n");
                    if checked {
                        let ok = self.fresh("mul_ok");
                        out.push_str("\ttestq %rdx, %rdx\n");
                        writeln!(out, "\tje {ok}").ok();
                        self.emit_set_loc(out);
                        out.push_str("\tcall tess_panic_overflow\n");
                        writeln!(out, "{ok}:").ok();
                    }
                }
            }
            BinOp::Div | BinOp::Rem => {
                let zero_ok = self.fresh("div_ok");
                out.push_str("\ttestq %rcx, %rcx\n");
                writeln!(out, "\tjne {zero_ok}").ok();
                self.emit_set_loc(out);
                out.push_str("\tcall tess_panic_div_zero\n");
                writeln!(out, "{zero_ok}:").ok();
                if signed {
                    let min_ok = self.fresh("div_min_ok");
                    out.push_str("\tmovabsq $0x8000000000000000, %rdx\n");
                    out.push_str("\tcmpq %rdx, %rax\n");
                    writeln!(out, "\tjne {min_ok}").ok();
                    out.push_str("\tcmpq $-1, %rcx\n");
                    writeln!(out, "\tjne {min_ok}").ok();
                    self.emit_set_loc(out);
                    out.push_str("\tcall tess_panic_overflow\n");
                    writeln!(out, "{min_ok}:").ok();
                    out.push_str("\tcqto\n\tidivq %rcx\n");
                } else {
                    out.push_str("\txorl %edx, %edx\n\tdivq %rcx\n");
                }
                if matches!(op, BinOp::Rem) {
                    out.push_str("\tmovq %rdx, %rax\n");
                }
            }
            BinOp::And => out.push_str("\tandq %rcx, %rax\n"),
            BinOp::Or => out.push_str("\torq %rcx, %rax\n"),
            BinOp::Xor => out.push_str("\txorq %rcx, %rax\n"),
            BinOp::Shl => out.push_str("\tshlq %cl, %rax\n"),
            BinOp::Shr => {
                if signed {
                    out.push_str("\tsarq %cl, %rax\n");
                } else {
                    out.push_str("\tshrq %cl, %rax\n");
                }
            }
        }
        if checked && narrow {
            self.emit_narrow_overflow_check(out, ty);
        }
        if narrow {
            self.normalize(out, ty);
        }
        self.store(out, dst, "%rax");
        Ok(())
    }

    /// `FloatToInt` casts are checked: NaN and values outside the target
    /// integer's range panic with R1001 before the hardware conversion. The
    /// raw `cvttsd2siq` silently yields `INT64_MIN` for those inputs.
    fn emit_float_to_int(&mut self, out: &mut String, from: &MirTy, to: &MirTy) {
        if matches!(from, MirTy::F32) {
            out.push_str("\tmovq %rax, %xmm0\n\tcvtss2sd %xmm0, %xmm0\n");
        } else {
            out.push_str("\tmovq %rax, %xmm0\n");
        }
        let finite = self.fresh("float_cast_finite");
        let upper_ok = self.fresh("float_cast_upper");
        let lower_ok = self.fresh("float_cast_lower");
        // NaN compares unordered with itself; every integer type excludes it.
        out.push_str("\tucomisd %xmm0, %xmm0\n");
        writeln!(out, "\tjnp {finite}").ok();
        self.emit_set_loc(out);
        out.push_str("\tcall tess_panic_overflow\n");
        writeln!(out, "{finite}:").ok();
        let (upper, lower) = float_cast_bounds(to);
        // value < upper
        writeln!(out, "\tmovabsq ${upper:#x}, %rax").ok();
        out.push_str("\tmovq %rax, %xmm1\n");
        out.push_str("\tucomisd %xmm1, %xmm0\n");
        writeln!(out, "\tjb {upper_ok}").ok();
        self.emit_set_loc(out);
        out.push_str("\tcall tess_panic_overflow\n");
        writeln!(out, "{upper_ok}:").ok();
        // value >= lower
        writeln!(out, "\tmovabsq ${lower:#x}, %rax").ok();
        out.push_str("\tmovq %rax, %xmm1\n");
        out.push_str("\tucomisd %xmm1, %xmm0\n");
        writeln!(out, "\tjae {lower_ok}").ok();
        self.emit_set_loc(out);
        out.push_str("\tcall tess_panic_overflow\n");
        writeln!(out, "{lower_ok}:").ok();
        if matches!(to, MirTy::U64) {
            // `cvttsd2siq` is signed-only; convert the upper half relative to
            // 2^63 and set the sign bit back.
            let low_half = self.fresh("float_cast_u64_low");
            let done = self.fresh("float_cast_u64_done");
            out.push_str("\tmovabsq $0x43e0000000000000, %rax\n");
            out.push_str("\tmovq %rax, %xmm1\n");
            out.push_str("\tucomisd %xmm1, %xmm0\n");
            writeln!(out, "\tjb {low_half}").ok();
            out.push_str("\tsubsd %xmm1, %xmm0\n");
            out.push_str("\tcvttsd2siq %xmm0, %rax\n");
            out.push_str("\tmovabsq $0x8000000000000000, %rdx\n");
            out.push_str("\txorq %rdx, %rax\n");
            writeln!(out, "\tjmp {done}").ok();
            writeln!(out, "{low_half}:").ok();
            out.push_str("\tcvttsd2siq %xmm0, %rax\n");
            writeln!(out, "{done}:").ok();
        } else {
            out.push_str("\tcvttsd2siq %xmm0, %rax\n");
            self.normalize(out, to);
        }
    }

    /// Narrow integers are computed in 64-bit and then truncated; the CPU
    /// overflow flag only describes the 64-bit result, so range-check the
    /// value against the declared type before `normalize` (R1001).
    fn emit_narrow_overflow_check(&mut self, out: &mut String, ty: &MirTy) {
        let (signed, bits) = match ty {
            MirTy::I8 => (true, 8),
            MirTy::I16 => (true, 16),
            MirTy::I32 => (true, 32),
            MirTy::U8 => (false, 8),
            MirTy::U16 => (false, 16),
            MirTy::U32 | MirTy::Char => (false, 32),
            _ => return,
        };
        let ok = self.fresh("narrow_ok");
        if signed {
            let max = (1i64 << (bits - 1)) - 1;
            let min = -(1i64 << (bits - 1));
            writeln!(out, "\tmovabsq ${max}, %rdx").ok();
            out.push_str("\tcmpq %rdx, %rax\n");
            writeln!(out, "\tjle {ok}_upper").ok();
            self.emit_set_loc(out);
            out.push_str("\tcall tess_panic_overflow\n");
            writeln!(out, "{ok}_upper:").ok();
            writeln!(out, "\tmovabsq ${min}, %rdx").ok();
            out.push_str("\tcmpq %rdx, %rax\n");
            writeln!(out, "\tjge {ok}").ok();
            self.emit_set_loc(out);
            out.push_str("\tcall tess_panic_overflow\n");
            writeln!(out, "{ok}:").ok();
        } else {
            let max = (1i64 << bits) - 1;
            writeln!(out, "\tmovabsq ${max}, %rdx").ok();
            out.push_str("\tcmpq %rdx, %rax\n");
            writeln!(out, "\tjbe {ok}").ok();
            self.emit_set_loc(out);
            out.push_str("\tcall tess_panic_overflow\n");
            writeln!(out, "{ok}:").ok();
        }
    }

    fn emit_overflow_check(&mut self, out: &mut String, signed: bool, multiply: bool) {
        let ok = self.fresh("no_overflow");
        if signed || multiply {
            writeln!(out, "\tjno {ok}").ok();
        } else {
            writeln!(out, "\tjnc {ok}").ok();
        }
        self.emit_set_loc(out);
        out.push_str("\tcall tess_panic_overflow\n");
        writeln!(out, "{ok}:").ok();
    }

    fn emit_unary(
        &mut self,
        out: &mut String,
        dst: VReg,
        ty: &MirTy,
        op: UnOp,
        value: VReg,
    ) -> Result<(), String> {
        self.load(out, value, "%rax");
        match op {
            UnOp::Neg if ty.is_float() => {
                if matches!(ty, MirTy::F32) {
                    out.push_str("\txorl $0x80000000, %eax\n");
                } else {
                    out.push_str("\tmovabsq $0x8000000000000000, %rcx\n\txorq %rcx, %rax\n");
                }
            }
            UnOp::Neg => {
                out.push_str("\tnegq %rax\n");
                self.normalize(out, ty);
            }
            UnOp::Not => out.push_str("\txorl $1, %eax\n"),
            UnOp::BitNot => out.push_str("\tnotq %rax\n"),
        }
        self.store(out, dst, "%rax");
        Ok(())
    }

    fn emit_compare(
        &mut self,
        out: &mut String,
        dst: VReg,
        ty: &MirTy,
        pred: CmpPred,
        lhs: VReg,
        rhs: VReg,
    ) -> Result<(), String> {
        if ty.is_float() {
            let suffix = if matches!(ty, MirTy::F32) { "ss" } else { "sd" };
            self.load(out, lhs, "%rax");
            out.push_str("\tmovq %rax, %xmm0\n");
            self.load(out, rhs, "%rax");
            out.push_str("\tmovq %rax, %xmm1\n");
            writeln!(out, "\tucomi{suffix} %xmm1, %xmm0").ok();
            match pred {
                CmpPred::Eq => out.push_str("\tsete %al\n\tsetnp %cl\n\tandb %cl, %al\n"),
                CmpPred::Ne => out.push_str("\tsetne %al\n\tsetp %cl\n\torb %cl, %al\n"),
                CmpPred::Lt => out.push_str("\tsetb %al\n\tsetnp %cl\n\tandb %cl, %al\n"),
                CmpPred::Le => out.push_str("\tsetbe %al\n\tsetnp %cl\n\tandb %cl, %al\n"),
                CmpPred::Gt => out.push_str("\tseta %al\n"),
                CmpPred::Ge => out.push_str("\tsetae %al\n"),
            };
            out.push_str("\tmovzbl %al, %eax\n");
            self.store(out, dst, "%rax");
            return Ok(());
        }

        self.load(out, lhs, "%rax");
        self.load(out, rhs, "%rcx");
        out.push_str("\tcmpq %rcx, %rax\n");
        let signed = ty.is_signed();
        match pred {
            CmpPred::Eq => out.push_str("\tsete %al\n"),
            CmpPred::Ne => out.push_str("\tsetne %al\n"),
            CmpPred::Lt => out.push_str(if signed {
                "\tsetl %al\n"
            } else {
                "\tsetb %al\n"
            }),
            CmpPred::Le => out.push_str(if signed {
                "\tsetle %al\n"
            } else {
                "\tsetbe %al\n"
            }),
            CmpPred::Gt => out.push_str(if signed {
                "\tsetg %al\n"
            } else {
                "\tseta %al\n"
            }),
            CmpPred::Ge => out.push_str(if signed {
                "\tsetge %al\n"
            } else {
                "\tsetae %al\n"
            }),
        }
        out.push_str("\tmovzbl %al, %eax\n");
        self.store(out, dst, "%rax");
        Ok(())
    }

    fn emit_cast(
        &mut self,
        out: &mut String,
        dst: VReg,
        from: &MirTy,
        to: &MirTy,
        kind: CastKind,
        value: VReg,
    ) -> Result<(), String> {
        self.load(out, value, "%rax");
        match kind {
            CastKind::Bitcast => {
                if matches!(from, MirTy::F32) && matches!(to, MirTy::F64) {
                    out.push_str(
                        "\tmovq %rax, %xmm0\n\tcvtss2sd %xmm0, %xmm0\n\tmovq %xmm0, %rax\n",
                    );
                } else if matches!(from, MirTy::F64) && matches!(to, MirTy::F32) {
                    out.push_str(
                        "\tmovq %rax, %xmm0\n\tcvtsd2ss %xmm0, %xmm0\n\tmovq %xmm0, %rax\n",
                    );
                }
            }
            CastKind::IntToFloat => {
                if matches!(to, MirTy::F32) {
                    out.push_str("\tcvtsi2ssq %rax, %xmm0\n\tmovq %xmm0, %rax\n");
                } else {
                    out.push_str("\tcvtsi2sdq %rax, %xmm0\n\tmovq %xmm0, %rax\n");
                }
            }
            CastKind::FloatToInt => {
                self.emit_float_to_int(out, from, to);
            }
            CastKind::Trunc | CastKind::SExt | CastKind::ZExt => {
                // Narrowing `as` is checked (R1001) in v0.5; widening casts
                // (SExt/ZExt) need no range check.
                if matches!(kind, CastKind::Trunc) {
                    self.emit_narrow_overflow_check(out, to);
                }
                if let Some(width) = int_width(to) {
                    if width < 64 {
                        match width {
                            1 => out.push_str("\tandl $0xff, %eax\n"),
                            2 => out.push_str("\tandl $0xffff, %eax\n"),
                            4 => out.push_str("\tmovl %eax, %eax\n"),
                            _ => {}
                        }
                        self.normalize(out, to);
                    }
                }
            }
        }
        self.store(out, dst, "%rax");
        Ok(())
    }

    fn emit_call(
        &mut self,
        out: &mut String,
        symbol: &str,
        args: &[VReg],
        dst: Option<VReg>,
        ret: &MirTy,
        callee: Option<VReg>,
    ) -> Result<(), String> {
        let mut arg_types = Vec::with_capacity(args.len());
        for arg in args {
            arg_types.push(self.ty_of(*arg)?);
        }
        self.emit_call_typed(out, Some(symbol), args, &arg_types, dst, ret, callee)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_call_typed(
        &mut self,
        out: &mut String,
        symbol: Option<&str>,
        args: &[VReg],
        arg_types: &[MirTy],
        dst: Option<VReg>,
        ret: &MirTy,
        callee: Option<VReg>,
    ) -> Result<(), String> {
        let symbol = match symbol {
            Some(symbol) => Some(resolve_symbol(symbol)?),
            None => None,
        };
        let panic_call = symbol.as_deref() == Some("tess_panic");
        if panic_call {
            // Record the statement location before `tess_panic` clobbers the
            // argument registers (v0.5 M24 fourth slice).
            self.emit_set_loc(out);
        }
        let symbol = match symbol {
            Some(symbol) => Some(sanitize_symbol(&symbol)?),
            None => None,
        };

        let gp_regs = self.abi.gp_regs();
        let fp_regs = self.abi.fp_regs();
        let shadow = self.abi.shadow_bytes();
        let mut gp_used = 0usize;
        let mut fp_used = 0usize;
        let mut stack_args: Vec<usize> = Vec::new();
        let mut register_args: Vec<(usize, Option<&'static str>, Option<&'static str>)> =
            Vec::new();
        for (index, ty) in arg_types.iter().enumerate() {
            if ty.is_float() {
                if fp_used < fp_regs.len() {
                    register_args.push((index, None, Some(fp_regs[fp_used])));
                    fp_used += 1;
                } else {
                    stack_args.push(index);
                }
            } else if gp_used < gp_regs.len() {
                register_args.push((index, Some(gp_regs[gp_used]), None));
                gp_used += 1;
            } else {
                stack_args.push(index);
            }
        }

        // Win64 reserves 32 bytes of shadow space for every call; stack
        // arguments follow it at `rsp + 32 + 8*i`. SysV has neither, so the
        // Linux output keeps `subq align16(8*n)` and `movq %rax, 8*i(%rsp)`.
        let stack_bytes = align16(8 * stack_args.len());
        let call_frame = shadow + stack_bytes;
        if call_frame > 0 {
            writeln!(out, "\tsubq ${call_frame}, %rsp").ok();
            for (position, index) in stack_args.iter().enumerate() {
                self.load(out, args[*index], "%rax");
                writeln!(out, "\tmovq %rax, {}(%rsp)", shadow + position * 8).ok();
            }
        }

        for (index, gp, fp) in &register_args {
            self.load(out, args[*index], "%rax");
            if let Some(reg) = gp {
                writeln!(out, "\tmovq %rax, {reg}").ok();
            } else if let Some(reg) = fp {
                writeln!(out, "\tmovq %rax, {reg}").ok();
            }
        }

        match (symbol, callee) {
            (Some(symbol), _) => {
                writeln!(out, "\tcall {symbol}").ok();
            }
            (None, Some(callee)) => {
                self.load(out, callee, "%r11");
                out.push_str("\tcall *%r11\n");
            }
            (None, None) => return Err("internal: call without a target".to_string()),
        }

        if call_frame > 0 {
            writeln!(out, "\taddq ${call_frame}, %rsp").ok();
        }

        if let Some(dst) = dst {
            if ret.is_float() {
                out.push_str("\tmovq %xmm0, %rax\n");
            } else {
                self.normalize(out, ret);
            }
            self.store(out, dst, "%rax");
        }
        Ok(())
    }

    fn emit_terminator(&mut self, out: &mut String, terminator: &Terminator) -> Result<(), String> {
        match terminator {
            Terminator::Goto(target) => {
                writeln!(out, "\tjmp .L{}_bb{target}", self.symbol).ok();
            }
            Terminator::CondBr {
                cond,
                then_block,
                else_block,
            } => {
                self.load(out, *cond, "%rax");
                out.push_str("\ttestq %rax, %rax\n");
                writeln!(
                    out,
                    "\tjne .L{}_bb{then_block}\n\tjmp .L{}_bb{else_block}",
                    self.symbol, self.symbol
                )
                .ok();
            }
            Terminator::Switch {
                value,
                default,
                cases,
            } => {
                self.load(out, *value, "%rax");
                for (case, target) in cases {
                    writeln!(out, "\tmovabsq ${case}, %rcx").ok();
                    out.push_str("\tcmpq %rcx, %rax\n");
                    writeln!(out, "\tje .L{}_bb{target}", self.symbol).ok();
                }
                writeln!(out, "\tjmp .L{}_bb{default}", self.symbol).ok();
            }
            Terminator::Return(value) => {
                // Pop before loading the return value: the runtime call
                // clobbers caller-saved registers, including `%rax`.
                self.emit_frame_pop(out);
                if let Some(value) = value {
                    if !matches!(self.function.ret, MirTy::Unit) {
                        self.load(out, *value, "%rax");
                        if self.function.ret.is_float() {
                            out.push_str("\tmovq %rax, %xmm0\n");
                        } else {
                            self.normalize(out, &self.function.ret);
                        }
                    }
                }
                writeln!(out, "\tjmp {}", self.epilogue).ok();
            }
            Terminator::Unreachable => out.push_str("\tud2\n"),
        }
        Ok(())
    }
}

/// Exclusive upper and inclusive lower bound of a checked float-to-integer
/// cast, encoded as `f64` bit patterns (`movabsq` immediates).
fn float_cast_bounds(ty: &MirTy) -> (u64, u64) {
    match ty {
        MirTy::I8 => (0x4060_0000_0000_0000, 0xc060_0000_0000_0000),
        MirTy::I16 => (0x40e0_0000_0000_0000, 0xc0e0_0000_0000_0000),
        MirTy::I32 => (0x41e0_0000_0000_0000, 0xc1e0_0000_0000_0000),
        MirTy::I64 => (0x43e0_0000_0000_0000, 0xc3e0_0000_0000_0000),
        MirTy::U8 => (0x4070_0000_0000_0000, 0x0000_0000_0000_0000),
        MirTy::U16 => (0x40f0_0000_0000_0000, 0x0000_0000_0000_0000),
        MirTy::U32 => (0x41f0_0000_0000_0000, 0x0000_0000_0000_0000),
        MirTy::U64 => (0x43f0_0000_0000_0000, 0x0000_0000_0000_0000),
        _ => (0x43e0_0000_0000_0000, 0xc3e0_0000_0000_0000),
    }
}

fn int_width(ty: &MirTy) -> Option<usize> {
    match ty {
        MirTy::I8 | MirTy::U8 => Some(1),
        MirTy::I16 | MirTy::U16 => Some(2),
        MirTy::I32 | MirTy::U32 | MirTy::Char => Some(4),
        MirTy::I64 | MirTy::U64 => Some(8),
        _ => None,
    }
}

fn elem_ty(ty: &MirTy) -> Option<&MirTy> {
    match ty {
        MirTy::Ptr(inner) => elem_ty(inner),
        MirTy::Array(inner) | MirTy::ArrayN(inner, _) => Some(inner),
        _ => None,
    }
}

/// `Map<K, V>` is the opaque `ptr<struct<Map<k,v>>>` memory type.
fn is_map_mir_ty(ty: &MirTy) -> bool {
    matches!(
        ty,
        MirTy::Ptr(inner)
            if matches!(inner.as_ref(), MirTy::Struct(name) if name.starts_with("Map<"))
    )
}

/// Buffer element kind: 0 plain, 1 `String`, 2 `Map` (v0.5 M23C 38th slice),
/// 3 nested array shell (the buffer also owns its buffer reference), 4 nested
/// `[String]` shell (only the shell is freed; v0.5 M23C 47th slice).
fn elem_kind(ty: &MirTy) -> u8 {
    match elem_ty(ty) {
        Some(MirTy::String) => 1,
        Some(inner) if is_map_mir_ty(inner) => 2,
        Some(MirTy::Ptr(deep)) => match deep.as_ref() {
            MirTy::Array(elem) | MirTy::ArrayN(elem, _) => {
                if matches!(elem.as_ref(), MirTy::String) {
                    4
                } else {
                    3
                }
            }
            _ => 0,
        },
        _ => 0,
    }
}

fn resolve_symbol(symbol: &str) -> Result<String, String> {
    match symbol {
        "print" => Ok("tess_print".to_string()),
        "eprint" => Ok("tess_eprint".to_string()),
        "eprintln" => Ok("tess_eprintln".to_string()),
        "panic" => Ok("tess_panic".to_string()),
        "format" | "assert" | "some" | "ok" | "err" => Err(format!(
            "E4008: builtin `{symbol}` needs AST-level lowering that the MIR backend does not implement yet"
        )),
        other => Ok(other.to_string()),
    }
}
