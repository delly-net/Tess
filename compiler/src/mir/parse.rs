//! mir-v1 text parser (v0.6.3): the inverse of [`MirProgram::render`].
//!
//! `tessrc build <file.mir>` uses this parser to read a `.mir` intermediate
//! representation file back into a [`MirProgram`]. The accepted grammar is
//! exactly the text produced by [`MirProgram::render`]: strict parsing, clear
//! line-numbered errors and no partial output. Structural/SSA invariants are
//! checked afterwards by [`MirProgram::verify`].

use std::collections::HashMap;

use crate::span::{Pos, Span};

use super::*;

/// Parse a `.mir` file body (schema `mir-v1`).
pub fn parse_program(text: &str) -> Result<MirProgram, String> {
    let raw_lines: Vec<(usize, &str)> = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim_end_matches('\r')))
        .collect();
    let mut index = 0usize;
    let next_non_empty = |from: usize| -> Option<(usize, &str)> {
        raw_lines[from..]
            .iter()
            .copied()
            .find(|(_, line)| !line.trim().is_empty())
    };

    let (line_no, header) = next_non_empty(index)
        .ok_or_else(|| "line 1: empty `.mir` file (expected `.mir mir-v1`)".to_string())?;
    if header.trim() != format!(".mir {MIR_SCHEMA}") {
        return Err(format!(
            "line {line_no}: unsupported schema `{}` (expected `.mir {MIR_SCHEMA}`)",
            header.trim()
        ));
    }
    // Advance past the header line.
    while index < raw_lines.len() && raw_lines[index].0 <= line_no {
        index += 1;
    }

    let mut program = MirProgram::new("");
    let mut target_seen = false;
    let mut strings: HashMap<String, String> = HashMap::new();

    while index < raw_lines.len() {
        let (number, raw) = raw_lines[index];
        index += 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".target ") {
            if target_seen {
                return Err(format!("line {number}: duplicate `.target` directive"));
            }
            let target = rest.trim();
            if target.is_empty() {
                return Err(format!("line {number}: `.target` requires a triple"));
            }
            program.target = target.to_string();
            target_seen = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".string ") {
            let mut line = Line::new(rest, number);
            let name = line.token()?;
            line.expect_char('=', "expected `=` in `.string` directive")?;
            line.skip_ws();
            let value = line.string_literal()?;
            line.skip_ws();
            if !line.eof() {
                return Err(format!(
                    "line {number}: unexpected trailing text in `.string` directive"
                ));
            }
            if strings.insert(name.clone(), value).is_some() {
                return Err(format!("line {number}: duplicate string symbol `{name}`"));
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".global ") {
            let mut line = Line::new(rest, number);
            let first = line.token()?;
            let (export, symbol) = if first == "pub" {
                (true, line.token()?)
            } else {
                (false, first)
            };
            line.expect_char(':', "expected `:` in `.global` directive")?;
            let ty = line.parse_ty()?;
            line.expect_char('=', "expected `=` in `.global` directive")?;
            let init = parse_const(&mut line, &ty, &strings)?;
            line.skip_ws();
            if !line.eof() {
                return Err(format!(
                    "line {number}: unexpected trailing text in `.global` directive"
                ));
            }
            program.globals.push(MirGlobal {
                symbol,
                ty,
                init,
                export,
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".extern ") {
            let mut line = Line::new(rest, number);
            let symbol = line.token()?;
            line.expect_char('(', "expected `(` in `.extern` directive")?;
            let params = line.parse_ty_list()?;
            line.expect_char(')', "expected `)` in `.extern` directive")?;
            line.expect_arrow()?;
            let ret = line.parse_ty()?;
            line.skip_ws();
            if !line.eof() {
                return Err(format!(
                    "line {number}: unexpected trailing text in `.extern` directive"
                ));
            }
            program.externs.push(MirExtern {
                symbol,
                params,
                ret,
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".func ") {
            let (function, consumed) =
                parse_function(rest, number, &raw_lines, index, &strings)?;
            index = consumed;
            program.functions.push(function);
            continue;
        }
        return Err(format!(
            "line {number}: unexpected top-level text `{}`",
            trimmed
        ));
    }

    if !target_seen {
        return Err("missing `.target` directive".to_string());
    }
    Ok(program)
}

fn parse_function(
    header: &str,
    header_line: usize,
    lines: &[(usize, &str)],
    mut index: usize,
    strings: &HashMap<String, String>,
) -> Result<(MirFunction, usize), String> {
    let mut line = Line::new(header, header_line);
    let first = line.symbol_word()?;
    let (export, symbol) = if first == "pub" {
        (true, line.symbol_word()?)
    } else {
        (false, first)
    };
    line.expect_char('(', "expected `(` in `.func` header")?;
    let mut params = Vec::new();
    line.skip_ws();
    if !line.peek_is(')') {
        loop {
            let ty = line.parse_ty()?;
            let reg = line.reg()?;
            params.push(MirParam {
                reg,
                ty,
                name: String::new(),
            });
            line.skip_ws();
            if line.eat_char(',') {
                continue;
            }
            break;
        }
    }
    line.expect_char(')', "expected `)` in `.func` header")?;
    line.expect_arrow()?;
    let ret = line.parse_ty()?;
    line.skip_ws();
    line.expect_char('{', "expected `{` in `.func` header")?;
    line.skip_ws();
    if !line.eof() {
        return Err(format!(
            "line {header_line}: unexpected trailing text in `.func` header"
        ));
    }

    let mut blocks: Vec<ParsedBlock> = Vec::new();
    let mut locals: Vec<MirLocal> = Vec::new();
    let mut current: Option<ParsedBlock> = None;
    let mut function_span: Option<Span> = None;
    let mut closed = false;

    while index < lines.len() {
        let (number, raw) = lines[index];
        index += 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "}" {
            closed = true;
            break;
        }
        if let Some(rest) = trimmed.strip_prefix(".local ") {
            let mut line = Line::new(rest, number);
            let slot = line.slot()?;
            line.expect_char(':', "expected `:` in `.local` directive")?;
            let ty = line.parse_ty()?;
            line.skip_ws();
            let name = if line.eat_char(';') {
                line.rest().trim().to_string()
            } else if line.eof() {
                String::new()
            } else {
                return Err(format!(
                    "line {number}: unexpected text in `.local` directive"
                ));
            };
            locals.push(MirLocal {
                slot,
                ty,
                name,
                debug: true,
                scope: None,
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_suffix(':') {
            if let Some(label_text) = rest.strip_prefix("bb") {
                if label_text.is_empty() || !label_text.chars().all(|c| c.is_ascii_digit()) {
                    return Err(format!("line {number}: invalid block label `{rest}`"));
                }
                if let Some(block) = current.take() {
                    if block.terminator.is_none() {
                        return Err(format!(
                            "line {number}: block bb{} has no terminator",
                            block.label
                        ));
                    }
                    blocks.push(block);
                }
                let label: BlockId = label_text
                    .parse()
                    .map_err(|_| format!("line {number}: invalid block label `{rest}`"))?;
                current = Some(ParsedBlock {
                    label,
                    instrs: Vec::new(),
                    terminator: None,
                });
                continue;
            }
        }
        let Some(block) = current.as_mut() else {
            return Err(format!(
                "line {number}: instruction outside a basic block"
            ));
        };
        if block.terminator.is_some() {
            return Err(format!(
                "line {number}: text after the terminator of block bb{}",
                block.label
            ));
        }
        let mut line = Line::new(trimmed, number);
        let first = line.peek_word();
        if matches!(
            first.as_str(),
            "br" | "cond_br" | "switch" | "return" | "unreachable"
        ) {
            let terminator = parse_terminator(&mut line)?;
            line.skip_ws();
            if !line.eof() {
                return Err(format!(
                    "line {number}: unexpected trailing text after terminator"
                ));
            }
            block.terminator = Some(terminator);
            continue;
        }
        let instr = parse_instr(&mut line, strings)?;
        line.skip_ws();
        if !line.eof() {
            return Err(format!(
                "line {number}: unexpected trailing text `{}`",
                line.rest()
            ));
        }
        if let MirInstr::SourceLoc { span } = &instr {
            if function_span.is_none() {
                function_span = Some(*span);
            }
        }
        block.instrs.push(instr);
    }

    if !closed {
        return Err(format!(
            "line {header_line}: function `{symbol}` is missing its closing `}}`"
        ));
    }
    if let Some(block) = current.take() {
        if block.terminator.is_none() {
            return Err(format!(
                "line {header_line}: block bb{} has no terminator",
                block.label
            ));
        }
        blocks.push(block);
    }
    if blocks.is_empty() {
        return Err(format!(
            "line {header_line}: function `{symbol}` has no basic blocks"
        ));
    }
    let blocks = blocks
        .into_iter()
        .map(|block| MirBlock {
            label: block.label,
            instrs: block.instrs,
            terminator: block.terminator.expect("terminator checked above"),
        })
        .collect();
    Ok((
        MirFunction {
            symbol,
            params,
            ret,
            blocks,
            locals,
            span: function_span.unwrap_or_default(),
            export,
        },
        index,
    ))
}

/// A basic block while parsing (terminator is optional until its line arrives).
#[derive(Debug, Clone)]
struct ParsedBlock {
    label: BlockId,
    instrs: Vec<MirInstr>,
    terminator: Option<Terminator>,
}

// The parser fills `MirBlock` directly with a placeholder terminator and sets
// the real one once its line is read; see `parse_function`.

fn parse_instr(line: &mut Line, strings: &HashMap<String, String>) -> Result<MirInstr, String> {
    line.skip_ws();
    let first = line.peek_word();
    if first == "source_loc" {
        line.word()?;
        let span = line.parse_span()?;
        return Ok(MirInstr::SourceLoc { span });
    }
    if first == "store" {
        line.word()?;
        let ty = line.parse_ty()?;
        let ptr = line.reg()?;
        line.expect_char(',', "expected `,` in `store`")?;
        let value = line.reg()?;
        return Ok(MirInstr::Store { ty, ptr, value });
    }
    if first == "field_set" {
        line.word()?;
        let ty = line.parse_ty()?;
        let base = line.reg()?;
        line.expect_char('+', "expected `+` in `field_set`")?;
        let offset = line.signed_int()?;
        line.expect_char(',', "expected `,` in `field_set`")?;
        let value = line.reg()?;
        return Ok(MirInstr::FieldSet {
            ty,
            base,
            offset,
            value,
        });
    }
    if first == "array_set" {
        line.word()?;
        let ty = line.parse_ty()?;
        let array = line.reg()?;
        line.expect_char(',', "expected `,` in `array_set`")?;
        let index = line.reg()?;
        line.expect_char(',', "expected `,` in `array_set`")?;
        let value = line.reg()?;
        return Ok(MirInstr::ArraySet {
            ty,
            array,
            index,
            value,
        });
    }
    if matches!(first.as_str(), "memcpy" | "memmove" | "memset") {
        line.word()?;
        let dst = line.reg()?;
        line.expect_char(',', "expected `,` in memory instruction")?;
        let second = line.reg()?;
        line.expect_char(',', "expected `,` in memory instruction")?;
        let third = line.reg()?;
        return Ok(match first.as_str() {
            "memcpy" => MirInstr::MemCopy {
                dst,
                src: second,
                len: third,
            },
            "memmove" => MirInstr::MemMove {
                dst,
                src: second,
                len: third,
            },
            _ => MirInstr::MemSet {
                dst,
                value: second,
                len: third,
            },
        });
    }
    if first == "call" || first == "runtime_call" {
        line.word()?;
        let (symbol, args, ret) = line.call_parts()?;
        return Ok(if first == "call" {
            MirInstr::Call {
                dst: None,
                symbol,
                args,
                ret,
            }
        } else {
            MirInstr::RuntimeCall {
                dst: None,
                symbol,
                args,
                ret,
            }
        });
    }
    if first == "call_indirect" {
        line.word()?;
        line.skip_ws();
        if !line.eat_prefix("fn(") {
            return Err(line.error("expected `fn(` in `call_indirect`".to_string()));
        }
        let params = line.parse_ty_list()?;
        line.expect_char(')', "expected `)` in `call_indirect`")?;
        line.expect_arrow()?;
        let ret = line.parse_ty()?;
        let callee = line.reg()?;
        let args = line.reg_list_paren()?;
        return Ok(MirInstr::CallIndirect {
            dst: None,
            callee,
            args,
            params,
            ret,
        });
    }

    // Assignment form: `<dst> = <op> ...`
    let dst = line.reg()?;
    line.expect_char('=', "expected `=` after destination register")?;
    let op = line.word()?;
    match op.as_str() {
        "const" => {
            let ty = line.parse_ty()?;
            let value = parse_const(line, &ty, strings)?;
            Ok(MirInstr::Const { dst, ty, value })
        }
        "copy" => {
            let ty = line.parse_ty()?;
            let src = line.reg()?;
            Ok(MirInstr::Copy { dst, ty, src })
        }
        "stack_addr" => {
            let ty = line.parse_ty()?;
            let slot = line.slot()?;
            Ok(MirInstr::StackAddr { dst, ty, slot })
        }
        "global_addr" => {
            let ty = line.parse_ty()?;
            let symbol = line.token()?;
            Ok(MirInstr::GlobalAddr { dst, ty, symbol })
        }
        "load" => {
            let ty = line.parse_ty()?;
            let ptr = line.reg()?;
            Ok(MirInstr::Load { dst, ty, ptr })
        }
        "ptr_offset" => {
            let ty = line.parse_ty()?;
            let base = line.reg()?;
            line.expect_char(',', "expected `,` in `ptr_offset`")?;
            let offset = line.signed_int()?;
            Ok(MirInstr::PtrOffset {
                dst,
                ty,
                base,
                offset,
            })
        }
        "neg" | "not" | "bitnot" => {
            let ty = line.parse_ty()?;
            let value = line.reg()?;
            let unop = match op.as_str() {
                "neg" => UnOp::Neg,
                "not" => UnOp::Not,
                _ => UnOp::BitNot,
            };
            Ok(MirInstr::Unary {
                dst,
                ty,
                op: unop,
                value,
            })
        }
        "struct_new" => {
            let ty = line.parse_ty()?;
            let fields = line.reg_list()?;
            Ok(MirInstr::StructNew { dst, ty, fields })
        }
        "field_get" => {
            let ty = line.parse_ty()?;
            let base = line.reg()?;
            line.expect_char('+', "expected `+` in `field_get`")?;
            let offset = line.signed_int()?;
            Ok(MirInstr::FieldGet {
                dst,
                ty,
                base,
                offset,
            })
        }
        "enum_new" => {
            let ty = line.parse_ty()?;
            let tag_word = line.word()?;
            if tag_word != "tag" {
                return Err(line.error(format!(
                    "expected `tag` in `enum_new`, found `{tag_word}`"
                )));
            }
            let tag = line.unsigned32()?;
            let payload = line.reg_list()?;
            Ok(MirInstr::EnumNew {
                dst,
                ty,
                tag,
                payload,
            })
        }
        "enum_tag" => {
            let ty = line.parse_ty()?;
            let value = line.reg()?;
            Ok(MirInstr::EnumTag { dst, ty, value })
        }
        "enum_payload" => {
            let ty = line.parse_ty()?;
            let value = line.reg()?;
            line.expect_char(',', "expected `,` in `enum_payload`")?;
            let index = line.unsigned32()?;
            Ok(MirInstr::EnumPayload {
                dst,
                ty,
                value,
                index,
            })
        }
        "array_new" => {
            let ty = line.parse_ty()?;
            let elems = line.reg_list()?;
            Ok(MirInstr::ArrayNew { dst, ty, elems })
        }
        "array_len" => {
            let ty = line.parse_ty()?;
            let array = line.reg()?;
            Ok(MirInstr::ArrayLen { dst, ty, array })
        }
        "array_get" => {
            let ty = line.parse_ty()?;
            let array = line.reg()?;
            line.expect_char(',', "expected `,` in `array_get`")?;
            let index = line.reg()?;
            Ok(MirInstr::ArrayGet {
                dst,
                ty,
                array,
                index,
            })
        }
        "call" | "runtime_call" => {
            let (symbol, args, ret) = line.call_parts()?;
            Ok(if op == "call" {
                MirInstr::Call {
                    dst: Some(dst),
                    symbol,
                    args,
                    ret,
                }
            } else {
                MirInstr::RuntimeCall {
                    dst: Some(dst),
                    symbol,
                    args,
                    ret,
                }
            })
        }
        "call_indirect" => {
            line.skip_ws();
            if !line.eat_prefix("fn(") {
                return Err(line.error("expected `fn(` in `call_indirect`".to_string()));
            }
            let params = line.parse_ty_list()?;
            line.expect_char(')', "expected `)` in `call_indirect`")?;
            line.expect_arrow()?;
            let ret = line.parse_ty()?;
            let callee = line.reg()?;
            let args = line.reg_list_paren()?;
            Ok(MirInstr::CallIndirect {
                dst: Some(dst),
                callee,
                args,
                params,
                ret,
            })
        }
        other if other.starts_with("cmp.") => {
            let pred = match &other["cmp.".len()..] {
                "eq" => CmpPred::Eq,
                "ne" => CmpPred::Ne,
                "lt" => CmpPred::Lt,
                "le" => CmpPred::Le,
                "gt" => CmpPred::Gt,
                "ge" => CmpPred::Ge,
                name => return Err(line.error(format!("unknown comparison `{name}`"))),
            };
            let ty = line.parse_ty()?;
            let lhs = line.reg()?;
            line.expect_char(',', "expected `,` in comparison")?;
            let rhs = line.reg()?;
            Ok(MirInstr::Compare {
                dst,
                ty,
                pred,
                lhs,
                rhs,
            })
        }
        other if other.starts_with("cast.") => {
            let kind = match &other["cast.".len()..] {
                "trunc" => CastKind::Trunc,
                "sext" => CastKind::SExt,
                "zext" => CastKind::ZExt,
                "bitcast" => CastKind::Bitcast,
                "int_to_float" => CastKind::IntToFloat,
                "float_to_int" => CastKind::FloatToInt,
                name => return Err(line.error(format!("unknown cast kind `{name}`"))),
            };
            let from = line.parse_ty()?;
            line.expect_arrow()?;
            let to = line.parse_ty()?;
            let value = line.reg()?;
            Ok(MirInstr::Cast {
                dst,
                from,
                to,
                kind,
                value,
            })
        }
        other => {
            let (base, checked) = match other.strip_suffix(".checked") {
                Some(base) => (base, true),
                None => (other, false),
            };
            let binop = match base {
                "add" => Some(BinOp::Add),
                "sub" => Some(BinOp::Sub),
                "mul" => Some(BinOp::Mul),
                "div" => Some(BinOp::Div),
                "rem" => Some(BinOp::Rem),
                "and" => Some(BinOp::And),
                "or" => Some(BinOp::Or),
                "xor" => Some(BinOp::Xor),
                "shl" => Some(BinOp::Shl),
                "shr" => Some(BinOp::Shr),
                _ => None,
            };
            let Some(binop) = binop else {
                return Err(line.error(format!("unknown instruction `{other}`")));
            };
            if checked && !binop.is_checked() {
                return Err(line.error(format!(
                    "`.checked` is not valid on `{}`",
                    binop.name()
                )));
            }
            let ty = line.parse_ty()?;
            let lhs = line.reg()?;
            line.expect_char(',', "expected `,` in binary instruction")?;
            let rhs = line.reg()?;
            Ok(MirInstr::Binary {
                dst,
                ty,
                op: binop,
                lhs,
                rhs,
                checked,
            })
        }
    }
}

fn parse_terminator(line: &mut Line) -> Result<Terminator, String> {
    let word = line.word()?;
    match word.as_str() {
        "br" => Ok(Terminator::Goto(line.block()?)),
        "cond_br" => {
            let cond = line.reg()?;
            line.expect_char(',', "expected `,` in `cond_br`")?;
            let then_block = line.block()?;
            line.expect_char(',', "expected `,` in `cond_br`")?;
            let else_block = line.block()?;
            Ok(Terminator::CondBr {
                cond,
                then_block,
                else_block,
            })
        }
        "switch" => {
            let value = line.reg()?;
            line.expect_char(',', "expected `,` in `switch`")?;
            let default = line.block()?;
            line.expect_char('[', "expected `[` in `switch`")?;
            let mut cases = Vec::new();
            line.skip_ws();
            if !line.peek_is(']') {
                loop {
                    let case = line.signed_int()?;
                    line.skip_ws();
                    if !line.eat_prefix("=>") {
                        return Err(line.error("expected `=>` in `switch`".to_string()));
                    }
                    let target = line.block()?;
                    cases.push((case, target));
                    line.skip_ws();
                    if line.eat_char(',') {
                        continue;
                    }
                    break;
                }
            }
            line.expect_char(']', "expected `]` in `switch`")?;
            Ok(Terminator::Switch {
                value,
                default,
                cases,
            })
        }
        "return" => {
            line.skip_ws();
            if line.eof() {
                Ok(Terminator::Return(None))
            } else {
                Ok(Terminator::Return(Some(line.reg()?)))
            }
        }
        "unreachable" => Ok(Terminator::Unreachable),
        other => Err(line.error(format!("unknown terminator `{other}`"))),
    }
}

fn parse_const(
    line: &mut Line,
    ty: &MirTy,
    strings: &HashMap<String, String>,
) -> Result<Const, String> {
    line.skip_ws();
    match ty {
        MirTy::Unit => {
            let word = line.word()?;
            if word != "unit" {
                return Err(line.error(format!("expected const `unit`, found `{word}`")));
            }
            Ok(Const::Unit)
        }
        MirTy::Bool => {
            let word = line.word()?;
            match word.as_str() {
                "true" => Ok(Const::Bool(true)),
                "false" => Ok(Const::Bool(false)),
                other => Err(line.error(format!("invalid bool constant `{other}`"))),
            }
        }
        MirTy::Char => {
            line.skip_ws();
            let ch = line.char_literal()?;
            Ok(Const::Char(ch))
        }
        MirTy::I8 | MirTy::I16 | MirTy::I32 | MirTy::I64 => {
            let value = line.signed_int()?;
            if *ty == MirTy::I8 && (value < i8::MIN as i64 || value > i8::MAX as i64)
                || *ty == MirTy::I16 && (value < i16::MIN as i64 || value > i16::MAX as i64)
                || *ty == MirTy::I32 && (value < i32::MIN as i64 || value > i32::MAX as i64)
            {
                return Err(line.error(format!("integer constant {value} does not fit {ty}")));
            }
            Ok(Const::Int(value))
        }
        MirTy::U8 | MirTy::U16 | MirTy::U32 | MirTy::U64 => {
            let value = line.unsigned_int()?;
            let max = match ty {
                MirTy::U8 => u8::MAX as u64,
                MirTy::U16 => u16::MAX as u64,
                MirTy::U32 => u32::MAX as u64,
                _ => u64::MAX,
            };
            if value > max {
                return Err(line.error(format!("integer constant {value} does not fit {ty}")));
            }
            Ok(Const::UInt(value))
        }
        MirTy::F32 => {
            let word = line.word()?;
            let hex = word
                .strip_prefix("f32:0x")
                .ok_or_else(|| line.error(format!("invalid f32 constant `{word}`")))?;
            let bits = u32::from_str_radix(hex, 16)
                .map_err(|_| line.error(format!("invalid f32 bits `{word}`")))?;
            Ok(Const::Float32(bits))
        }
        MirTy::F64 => {
            let word = line.word()?;
            let hex = word
                .strip_prefix("f64:0x")
                .ok_or_else(|| line.error(format!("invalid f64 constant `{word}`")))?;
            let bits = u64::from_str_radix(hex, 16)
                .map_err(|_| line.error(format!("invalid f64 bits `{word}`")))?;
            Ok(Const::Float64(bits))
        }
        MirTy::String => {
            line.skip_ws();
            if line.peek_is('"') {
                let text = line.string_literal()?;
                return Ok(Const::Str(text));
            }
            if !line.eat_prefix("str(") {
                return Err(line.error(format!(
                    "invalid string constant `{}`",
                    line.rest()
                )));
            }
            let inner = line.token()?;
            line.expect_char(')', "expected `)` after string symbol")?;
            let text = strings
                .get(&inner)
                .ok_or_else(|| line.error(format!("unknown string symbol `{inner}`")))?;
            Ok(Const::Str(text.clone()))
        }
        other => Err(line.error(format!("cannot have a constant of type `{other}`"))),
    }
}

// ---------------------------------------------------------------------------
// Line cursor
// ---------------------------------------------------------------------------

struct Line {
    chars: Vec<char>,
    pos: usize,
    number: usize,
}

impl Line {
    fn new(text: &str, number: usize) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
            number,
        }
    }

    fn error(&self, message: String) -> String {
        format!("line {}: {message}", self.number)
    }

    fn eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn rest(&self) -> String {
        self.chars[self.pos..].iter().collect()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_is(&self, ch: char) -> bool {
        self.peek() == Some(ch)
    }

    fn eat_char(&mut self, ch: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_char(&mut self, ch: char, message: &str) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(ch) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(format!("{message} (found `{}`)", self.rest())))
        }
    }

    fn eat_prefix(&mut self, prefix: &str) -> bool {
        self.skip_ws();
        let chars: Vec<char> = prefix.chars().collect();
        if self.pos + chars.len() <= self.chars.len()
            && self.chars[self.pos..self.pos + chars.len()] == chars[..]
        {
            self.pos += chars.len();
            true
        } else {
            false
        }
    }

    fn expect_arrow(&mut self) -> Result<(), String> {
        self.skip_ws();
        if !self.eat_prefix("->") {
            return Err(self.error("expected `->`".to_string()));
        }
        Ok(())
    }

    /// Word until whitespace or a delimiter (does not consume trailing spaces).
    fn token(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.eof() {
            return Err(self.error("unexpected end of line".to_string()));
        }
        let start = self.pos;
        while self.pos < self.chars.len() {
            let ch = self.chars[self.pos];
            if ch.is_whitespace()
                || matches!(
                    ch,
                    ',' | '(' | ')' | '[' | ']' | '{' | '}' | ':' | ';' | '+' | '='
                )
            {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.error(format!(
                "expected a token, found `{}`",
                self.rest()
            )));
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn word(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.eof() {
            return Err(self.error("unexpected end of line".to_string()));
        }
        let start = self.pos;
        while self.pos < self.chars.len() && !self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn peek_word(&self) -> String {
        let mut pos = self.pos;
        while pos < self.chars.len() && self.chars[pos].is_whitespace() {
            pos += 1;
        }
        let start = pos;
        while pos < self.chars.len() && !self.chars[pos].is_whitespace() {
            pos += 1;
        }
        self.chars[start..pos].iter().collect()
    }

    fn ident_word(&mut self) -> String {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.chars.len()
            && (self.chars[self.pos].is_ascii_alphanumeric() || self.chars[self.pos] == '_')
        {
            self.pos += 1;
        }
        self.chars[start..self.pos].iter().collect()
    }

    fn parse_ty(&mut self) -> Result<MirTy, String> {
        self.skip_ws();
        if self.eat_prefix("ptr<") {
            let inner = self.parse_ty()?;
            self.expect_char('>', "expected `>` after pointer pointee")?;
            return Ok(MirTy::Ptr(Box::new(inner)));
        }
        if self.eat_prefix("fnptr(") {
            let mut params = Vec::new();
            self.skip_ws();
            if !self.peek_is(')') {
                loop {
                    params.push(self.parse_ty()?);
                    self.skip_ws();
                    if self.eat_char(',') {
                        continue;
                    }
                    break;
                }
            }
            self.expect_char(')', "expected `)` in `fnptr` type")?;
            self.expect_arrow()?;
            let ret = self.parse_ty()?;
            return Ok(MirTy::FnPtr(params, Box::new(ret)));
        }
        if self.eat_prefix("struct<") {
            let name = self.angle_name()?;
            return Ok(MirTy::Struct(name));
        }
        if self.eat_prefix("enum<") {
            let name = self.angle_name()?;
            return Ok(MirTy::Enum(name));
        }
        if self.eat_char('[') {
            let inner = self.parse_ty()?;
            self.skip_ws();
            if self.eat_char(';') {
                let len = self.unsigned_int()?;
                self.expect_char(']', "expected `]` in array type")?;
                return Ok(MirTy::ArrayN(
                    Box::new(inner),
                    usize::try_from(len)
                        .map_err(|_| self.error("array length out of range".to_string()))?,
                ));
            }
            self.expect_char(']', "expected `]` in array type")?;
            return Ok(MirTy::Array(Box::new(inner)));
        }
        let word = self.ident_word();
        let ty = match word.as_str() {
            "unit" => MirTy::Unit,
            "bool" => MirTy::Bool,
            "char" => MirTy::Char,
            "i8" => MirTy::I8,
            "i16" => MirTy::I16,
            "i32" => MirTy::I32,
            "i64" => MirTy::I64,
            "u8" => MirTy::U8,
            "u16" => MirTy::U16,
            "u32" => MirTy::U32,
            "u64" => MirTy::U64,
            "f32" => MirTy::F32,
            "f64" => MirTy::F64,
            "string" => MirTy::String,
            other => {
                return Err(self.error(format!(
                    "unknown type `{other}` (found `{}`)",
                    self.rest()
                )));
            }
        };
        Ok(ty)
    }

    fn angle_name(&mut self) -> Result<String, String> {
        let start = self.pos;
        let mut depth = 1usize;
        while self.pos < self.chars.len() {
            match self.chars[self.pos] {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        let name: String = self.chars[start..self.pos].iter().collect();
                        self.pos += 1;
                        return Ok(name);
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        Err(self.error("unterminated `<...>` type name".to_string()))
    }

    fn parse_ty_list(&mut self) -> Result<Vec<MirTy>, String> {
        let mut params = Vec::new();
        self.skip_ws();
        if self.peek_is(')') {
            return Ok(params);
        }
        loop {
            params.push(self.parse_ty()?);
            self.skip_ws();
            if self.eat_char(',') {
                continue;
            }
            break;
        }
        Ok(params)
    }

    fn reg(&mut self) -> Result<VReg, String> {
        let token = self.token()?;
        let digits = token
            .strip_prefix('v')
            .ok_or_else(|| self.error(format!("expected `v<number>`, found `{token}`")))?;
        digits
            .parse::<VReg>()
            .map_err(|_| self.error(format!("invalid virtual register `{token}`")))
    }

    fn block(&mut self) -> Result<BlockId, String> {
        let token = self.token()?;
        let digits = token
            .strip_prefix("bb")
            .ok_or_else(|| self.error(format!("expected `bb<number>`, found `{token}`")))?;
        digits
            .parse::<BlockId>()
            .map_err(|_| self.error(format!("invalid block label `{token}`")))
    }

    fn slot(&mut self) -> Result<SlotId, String> {
        let token = self.token()?;
        let digits = token
            .strip_prefix("slot")
            .ok_or_else(|| self.error(format!("expected `slot<number>`, found `{token}`")))?;
        digits
            .parse::<SlotId>()
            .map_err(|_| self.error(format!("invalid slot `{token}`")))
    }

    fn signed_int(&mut self) -> Result<i64, String> {
        let token = self.token()?;
        token
            .parse::<i64>()
            .map_err(|_| self.error(format!("invalid integer `{token}`")))
    }

    fn unsigned_int(&mut self) -> Result<u64, String> {
        let token = self.token()?;
        token
            .parse::<u64>()
            .map_err(|_| self.error(format!("invalid unsigned integer `{token}`")))
    }

    fn unsigned32(&mut self) -> Result<u32, String> {
        let token = self.token()?;
        token
            .parse::<u32>()
            .map_err(|_| self.error(format!("invalid unsigned integer `{token}`")))
    }

    fn reg_list(&mut self) -> Result<Vec<VReg>, String> {
        self.expect_char('[', "expected `[` before register list")?;
        let mut regs = Vec::new();
        self.skip_ws();
        if !self.peek_is(']') {
            loop {
                regs.push(self.reg()?);
                self.skip_ws();
                if self.eat_char(',') {
                    continue;
                }
                break;
            }
        }
        self.expect_char(']', "expected `]` after register list")?;
        Ok(regs)
    }

    fn reg_list_paren(&mut self) -> Result<Vec<VReg>, String> {
        self.expect_char('(', "expected `(` before argument list")?;
        let mut regs = Vec::new();
        self.skip_ws();
        if !self.peek_is(')') {
            loop {
                regs.push(self.reg()?);
                self.skip_ws();
                if self.eat_char(',') {
                    continue;
                }
                break;
            }
        }
        self.expect_char(')', "expected `)` after argument list")?;
        Ok(regs)
    }

    /// A symbol word up to whitespace or `(`; allows module-qualified `::`
    /// names (v0.6.6 `.tlb` round-trips).
    fn symbol_word(&mut self) -> Result<String, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.chars.len()
            && self.chars[self.pos] != '('
            && !self.chars[self.pos].is_whitespace()
        {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.error("expected a symbol".to_string()));
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn call_parts(&mut self) -> Result<(String, Vec<VReg>, MirTy), String> {
        let symbol = self.symbol_word()?;
        self.skip_ws();
        let args = self.reg_list_paren()?;
        self.expect_arrow()?;
        let ret = self.parse_ty()?;
        Ok((symbol, args, ret))
    }

    fn parse_span(&mut self) -> Result<Span, String> {
        let token = self.word()?;
        let (start_text, end_text) = token
            .split_once("..")
            .ok_or_else(|| self.error(format!("invalid source location `{token}`")))?;
        let span_pos = |text: &str| -> Result<Pos, String> {
            let (line, column) = text
                .split_once(':')
                .ok_or_else(|| self.error(format!("invalid source position `{text}`")))?;
            let line = line
                .parse::<u32>()
                .map_err(|_| self.error(format!("invalid source line `{line}`")))?;
            let column = column
                .parse::<u32>()
                .map_err(|_| self.error(format!("invalid source column `{column}`")))?;
            Ok(Pos::new(0, line, column))
        };
        Ok(Span::new(span_pos(start_text)?, span_pos(end_text)?))
    }

    fn string_literal(&mut self) -> Result<String, String> {
        self.expect_char('"', "expected `\"` to start a string literal")?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.peek() else {
                return Err(self.error("unterminated string literal".to_string()));
            };
            self.pos += 1;
            match ch {
                '"' => return Ok(out),
                '\\' => out.push(self.escape_char()?),
                other => out.push(other),
            }
        }
    }

    fn char_literal(&mut self) -> Result<char, String> {
        self.expect_char('\'', "expected `'` to start a char literal")?;
        let Some(ch) = self.peek() else {
            return Err(self.error("unterminated char literal".to_string()));
        };
        self.pos += 1;
        let value = if ch == '\\' {
            self.escape_char()?
        } else if ch == '\'' {
            return Err(self.error("empty char literal".to_string()));
        } else {
            ch
        };
        self.expect_char('\'', "expected closing `'` of char literal")?;
        Ok(value)
    }

    fn escape_char(&mut self) -> Result<char, String> {
        let Some(ch) = self.peek() else {
            return Err(self.error("unterminated escape sequence".to_string()));
        };
        self.pos += 1;
        match ch {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            '0' => Ok('\0'),
            '\\' => Ok('\\'),
            '"' => Ok('"'),
            '\'' => Ok('\''),
            'u' => {
                if !self.eat_char('{') {
                    return Err(self.error("expected `{` after `\\u`".to_string()));
                }
                let start = self.pos;
                let mut digits = String::new();
                while self.pos < self.chars.len() && self.chars[self.pos] != '}' {
                    digits.push(self.chars[self.pos]);
                    self.pos += 1;
                }
                if self.pos == start || !self.eat_char('}') {
                    return Err(self.error("invalid `\\u{...}` escape".to_string()));
                }
                let code = u32::from_str_radix(&digits, 16)
                    .map_err(|_| self.error(format!("invalid unicode escape `{digits}`")))?;
                char::from_u32(code)
                    .ok_or_else(|| self.error(format!("invalid unicode scalar U+{code:X}")))
            }
            other => Err(self.error(format!("unknown escape sequence `\\{other}`"))),
        }
    }
}
