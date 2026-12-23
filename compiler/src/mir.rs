//! Tess MIR (M18): a target-independent, explicitly-typed intermediate
//! representation produced from the typed AST.
//!
//! The design follows `design/plan/v0.5升级计划.md` §4:
//!
//! * types are already resolved (no type variables, no generic parameters);
//! * control flow is explicit — functions are a list of basic blocks, each with
//!   exactly one terminator;
//! * memory is explicit — addressable locals live in stack slots reached with
//!   `stack_addr` and read/written with `load`/`store`;
//! * every value is a single-assignment virtual register (`VReg`), which keeps
//!   the verifier and later register allocation simple;
//! * printing is deterministic: functions, externals, globals and the string
//!   pool are emitted in a fixed (dictionary) order and contain no timestamps,
//!   host names or absolute paths.
//!
//! The module deliberately contains no LLVM types or values.

use std::collections::BTreeMap;
use std::fmt;

use crate::span::Span;

/// Schema tag written as the first line of every `.mir` file.
pub const MIR_SCHEMA: &str = "mir-v1";

/// Virtual register index inside a function.
pub type VReg = u32;

/// Basic-block index inside a function.
pub type BlockId = u32;

/// Stack-slot index inside a function.
pub type SlotId = u32;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A resolved MIR type. Composite values use the runtime heap representation
/// (a pointer); scalar values are machine scalars.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MirTy {
    Unit,
    Bool,
    Char,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    /// Pointer to a value of the given type.
    Ptr(Box<MirTy>),
    /// Non-capturing function pointer.
    FnPtr(Vec<MirTy>, Box<MirTy>),
    /// Struct type, identified by its (already mangled) canonical name.
    Struct(String),
    /// Enum type, identified by its (already mangled) canonical name.
    Enum(String),
    /// Dynamically sized array `[T]`; runtime representation `{i64 len, ptr}`.
    Array(Box<MirTy>),
    /// Fixed-size array `[T; N]`.
    ArrayN(Box<MirTy>, usize),
    /// `String` — runtime representation `TessStr*`.
    String,
}

impl MirTy {
    pub fn unit() -> Self {
        MirTy::Unit
    }

    pub fn i64() -> Self {
        MirTy::I64
    }

    pub fn ptr(inner: MirTy) -> Self {
        MirTy::Ptr(Box::new(inner))
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            MirTy::I8
                | MirTy::I16
                | MirTy::I32
                | MirTy::I64
                | MirTy::U8
                | MirTy::U16
                | MirTy::U32
                | MirTy::U64
        )
    }

    pub fn is_signed(&self) -> bool {
        matches!(self, MirTy::I8 | MirTy::I16 | MirTy::I32 | MirTy::I64)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, MirTy::F32 | MirTy::F64)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn is_scalar(&self) -> bool {
        self.is_integer()
            || self.is_float()
            || matches!(
                self,
                MirTy::Bool | MirTy::Char | MirTy::Ptr(_) | MirTy::FnPtr(_, _)
            )
    }
}

impl fmt::Display for MirTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MirTy::Unit => f.write_str("unit"),
            MirTy::Bool => f.write_str("bool"),
            MirTy::Char => f.write_str("char"),
            MirTy::I8 => f.write_str("i8"),
            MirTy::I16 => f.write_str("i16"),
            MirTy::I32 => f.write_str("i32"),
            MirTy::I64 => f.write_str("i64"),
            MirTy::U8 => f.write_str("u8"),
            MirTy::U16 => f.write_str("u16"),
            MirTy::U32 => f.write_str("u32"),
            MirTy::U64 => f.write_str("u64"),
            MirTy::F32 => f.write_str("f32"),
            MirTy::F64 => f.write_str("f64"),
            MirTy::Ptr(inner) => write!(f, "ptr<{inner}>"),
            MirTy::FnPtr(params, ret) => {
                let params = params
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "fnptr({params}) -> {ret}")
            }
            MirTy::Struct(name) => write!(f, "struct<{name}>"),
            MirTy::Enum(name) => write!(f, "enum<{name}>"),
            MirTy::Array(inner) => write!(f, "[{inner}]"),
            MirTy::ArrayN(inner, len) => write!(f, "[{inner}; {len}]"),
            MirTy::String => f.write_str("string"),
        }
    }
}

// ---------------------------------------------------------------------------
// Constants and operators
// ---------------------------------------------------------------------------

/// A compile-time constant. Floating-point values are stored as raw bits so
/// that printing is byte-for-byte deterministic across platforms.
#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Int(i64),
    UInt(u64),
    Float32(u32),
    Float64(u64),
    Bool(bool),
    Char(char),
    Str(String),
    Unit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::Rem => "rem",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::Xor => "xor",
            BinOp::Shl => "shl",
            BinOp::Shr => "shr",
        }
    }

    pub fn is_checked(self) -> bool {
        matches!(
            self,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

impl UnOp {
    pub fn name(self) -> &'static str {
        match self {
            UnOp::Neg => "neg",
            UnOp::Not => "not",
            UnOp::BitNot => "bitnot",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpPred {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpPred {
    pub fn name(self) -> &'static str {
        match self {
            CmpPred::Eq => "eq",
            CmpPred::Ne => "ne",
            CmpPred::Lt => "lt",
            CmpPred::Le => "le",
            CmpPred::Gt => "gt",
            CmpPred::Ge => "ge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastKind {
    Trunc,
    SExt,
    ZExt,
    Bitcast,
    IntToFloat,
    FloatToInt,
}

impl CastKind {
    pub fn name(self) -> &'static str {
        match self {
            CastKind::Trunc => "trunc",
            CastKind::SExt => "sext",
            CastKind::ZExt => "zext",
            CastKind::Bitcast => "bitcast",
            CastKind::IntToFloat => "int_to_float",
            CastKind::FloatToInt => "float_to_int",
        }
    }
}

// ---------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum MirInstr {
    /// Scalar/string constant.
    Const { dst: VReg, ty: MirTy, value: Const },
    /// Value copy (typed; keeps the comparison between SSA values explicit).
    Copy { dst: VReg, ty: MirTy, src: VReg },
    /// Address of a stack slot.
    StackAddr { dst: VReg, ty: MirTy, slot: SlotId },
    /// Address of a global symbol (including the string pool).
    GlobalAddr {
        dst: VReg,
        ty: MirTy,
        symbol: String,
    },
    /// Load a value of type `ty` from `ptr`.
    Load { dst: VReg, ty: MirTy, ptr: VReg },
    /// Store a value of type `ty` through `ptr`.
    Store { ty: MirTy, ptr: VReg, value: VReg },
    /// Byte-wise pointer arithmetic.
    PtrOffset {
        dst: VReg,
        ty: MirTy,
        base: VReg,
        offset: i64,
    },
    /// Integer/float arithmetic. `checked` arithmetic traps on overflow/zero
    /// division by branching to the function's panic block in later stages.
    Binary {
        dst: VReg,
        ty: MirTy,
        op: BinOp,
        lhs: VReg,
        rhs: VReg,
        checked: bool,
    },
    Unary {
        dst: VReg,
        ty: MirTy,
        op: UnOp,
        value: VReg,
    },
    Compare {
        dst: VReg,
        ty: MirTy,
        pred: CmpPred,
        lhs: VReg,
        rhs: VReg,
    },
    Cast {
        dst: VReg,
        from: MirTy,
        to: MirTy,
        kind: CastKind,
        value: VReg,
    },
    /// Direct call to a known symbol (user function, runtime primitive or
    /// external C symbol).
    Call {
        dst: Option<VReg>,
        symbol: String,
        args: Vec<VReg>,
        ret: MirTy,
    },
    /// Call through a function pointer.
    CallIndirect {
        dst: Option<VReg>,
        callee: VReg,
        args: Vec<VReg>,
        params: Vec<MirTy>,
        ret: MirTy,
    },
    /// Construct a struct value from its fields (declaration order).
    StructNew {
        dst: VReg,
        ty: MirTy,
        fields: Vec<VReg>,
    },
    /// Read a field at a byte offset from a struct pointer.
    FieldGet {
        dst: VReg,
        ty: MirTy,
        base: VReg,
        offset: i64,
    },
    /// Write a field at a byte offset through a struct pointer.
    FieldSet {
        ty: MirTy,
        base: VReg,
        offset: i64,
        value: VReg,
    },
    /// Construct an enum value: `{i64 tag, payload...}`.
    EnumNew {
        dst: VReg,
        ty: MirTy,
        tag: u32,
        payload: Vec<VReg>,
    },
    /// Read the discriminant.
    EnumTag { dst: VReg, ty: MirTy, value: VReg },
    /// Read payload slot `index` (0-based, after the tag).
    EnumPayload {
        dst: VReg,
        ty: MirTy,
        value: VReg,
        index: u32,
    },
    /// Build a dynamic array from a list of elements.
    ArrayNew {
        dst: VReg,
        ty: MirTy,
        elems: Vec<VReg>,
    },
    /// Array length (`i64`).
    ArrayLen { dst: VReg, ty: MirTy, array: VReg },
    /// Load an element (bounds are checked by the lowering).
    ArrayGet {
        dst: VReg,
        ty: MirTy,
        array: VReg,
        index: VReg,
    },
    /// Store an element (bounds are checked by the lowering).
    ArraySet {
        ty: MirTy,
        array: VReg,
        index: VReg,
        value: VReg,
    },
    /// Copy `len` bytes from `src` to `dst` (non-overlapping).
    MemCopy { dst: VReg, src: VReg, len: VReg },
    /// Copy `len` bytes from `src` to `dst`, supporting overlap.
    MemMove { dst: VReg, src: VReg, len: VReg },
    /// Fill `len` bytes at `dst` with the low byte of `value`.
    MemSet { dst: VReg, value: VReg, len: VReg },
    /// Runtime primitive call (ARC, panic, standard library).
    RuntimeCall {
        dst: Option<VReg>,
        symbol: String,
        args: Vec<VReg>,
        ret: MirTy,
    },
    /// Debug location marker used by the line table and panic reports.
    SourceLoc { span: Span },
}

impl MirInstr {
    /// The virtual register defined by this instruction, if any.
    pub fn dst(&self) -> Option<(VReg, MirTy)> {
        match self {
            MirInstr::Const { dst, ty, .. }
            | MirInstr::Copy { dst, ty, .. }
            | MirInstr::StackAddr { dst, ty, .. }
            | MirInstr::GlobalAddr { dst, ty, .. }
            | MirInstr::Load { dst, ty, .. }
            | MirInstr::PtrOffset { dst, ty, .. }
            | MirInstr::Binary { dst, ty, .. }
            | MirInstr::Unary { dst, ty, .. }
            | MirInstr::StructNew { dst, ty, .. }
            | MirInstr::FieldGet { dst, ty, .. }
            | MirInstr::EnumNew { dst, ty, .. }
            | MirInstr::EnumTag { dst, ty, .. }
            | MirInstr::EnumPayload { dst, ty, .. }
            | MirInstr::ArrayNew { dst, ty, .. }
            | MirInstr::ArrayLen { dst, ty, .. }
            | MirInstr::ArrayGet { dst, ty, .. } => Some((*dst, ty.clone())),
            MirInstr::Compare { dst, .. } => Some((*dst, MirTy::Bool)),
            MirInstr::Cast { dst, to, .. } => Some((*dst, to.clone())),
            MirInstr::Call { dst, ret, .. }
            | MirInstr::CallIndirect { dst, ret, .. }
            | MirInstr::RuntimeCall { dst, ret, .. } => dst.map(|dst| (dst, ret.clone())),
            MirInstr::Store { .. }
            | MirInstr::FieldSet { .. }
            | MirInstr::ArraySet { .. }
            | MirInstr::MemCopy { .. }
            | MirInstr::MemMove { .. }
            | MirInstr::MemSet { .. }
            | MirInstr::SourceLoc { .. } => None,
        }
    }

    /// Virtual registers read by this instruction.
    pub fn uses(&self) -> Vec<VReg> {
        match self {
            MirInstr::Const { .. }
            | MirInstr::StackAddr { .. }
            | MirInstr::GlobalAddr { .. }
            | MirInstr::SourceLoc { .. } => Vec::new(),
            MirInstr::Copy { src, .. } => vec![*src],
            MirInstr::Load { ptr, .. } => vec![*ptr],
            MirInstr::Store { ptr, value, .. } => vec![*ptr, *value],
            MirInstr::PtrOffset { base, .. } => vec![*base],
            MirInstr::Binary { lhs, rhs, .. } => vec![*lhs, *rhs],
            MirInstr::Unary { value, .. } => vec![*value],
            MirInstr::Compare { lhs, rhs, .. } => vec![*lhs, *rhs],
            MirInstr::Cast { value, .. } => vec![*value],
            MirInstr::Call { args, .. } | MirInstr::RuntimeCall { args, .. } => args.clone(),
            MirInstr::CallIndirect { callee, args, .. } => {
                let mut uses = vec![*callee];
                uses.extend(args.iter().copied());
                uses
            }
            MirInstr::StructNew { fields, .. }
            | MirInstr::EnumNew {
                payload: fields, ..
            } => fields.clone(),
            MirInstr::FieldGet { base, .. } | MirInstr::EnumTag { value: base, .. } => vec![*base],
            MirInstr::EnumPayload { value, .. } => vec![*value],
            MirInstr::FieldSet { base, value, .. } => vec![*base, *value],
            MirInstr::ArrayNew { elems, .. } => elems.clone(),
            MirInstr::ArrayLen { array, .. } => vec![*array],
            MirInstr::ArrayGet { array, index, .. } => vec![*array, *index],
            MirInstr::ArraySet {
                array,
                index,
                value,
                ..
            } => vec![*array, *index, *value],
            MirInstr::MemCopy { dst, src, len } | MirInstr::MemMove { dst, src, len } => {
                vec![*dst, *src, *len]
            }
            MirInstr::MemSet { dst, value, len } => vec![*dst, *value, *len],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    Goto(BlockId),
    CondBr {
        cond: VReg,
        then_block: BlockId,
        else_block: BlockId,
    },
    Switch {
        value: VReg,
        default: BlockId,
        cases: Vec<(i64, BlockId)>,
    },
    Return(Option<VReg>),
    Unreachable,
}

impl Terminator {
    /// Branch targets referenced by this terminator, in source order.
    pub fn targets(&self) -> Vec<BlockId> {
        match self {
            Terminator::Goto(target) => vec![*target],
            Terminator::CondBr {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Terminator::Switch { default, cases, .. } => {
                let mut targets = vec![*default];
                targets.extend(cases.iter().map(|(_, target)| *target));
                targets
            }
            Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
        }
    }

    pub fn uses(&self) -> Vec<VReg> {
        match self {
            Terminator::CondBr { cond, .. } => vec![*cond],
            Terminator::Switch { value, .. } => vec![*value],
            Terminator::Return(Some(value)) => vec![*value],
            Terminator::Goto(_) | Terminator::Return(None) | Terminator::Unreachable => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Program structure
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct MirParam {
    pub reg: VReg,
    pub ty: MirTy,
    pub name: String,
}

/// Lexical scope of a source-level local, expressed as start/end positions
/// inside the function's basic blocks (v0.5 M22W).
///
/// Positions are `(block, instruction index)`; an instruction index equal to
/// the block's instruction count means "after the last instruction, before
/// the terminator". The backend turns these into `.tessdbgscope` markers so
/// `debug.rs` can emit a `.debug_loc` location list whose address range covers
/// exactly the lexical scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DebugScope {
    pub start_block: BlockId,
    pub start_instr: u32,
    pub end_block: BlockId,
    pub end_instr: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirLocal {
    pub slot: SlotId,
    pub ty: MirTy,
    pub name: String,
    /// True for source-level bindings (`let`/`var`/`for`/`match`). Internal
    /// lowering temporaries stay false so DWARF only lists user variables
    /// (v0.5 M22V).
    pub debug: bool,
    /// Lexical scope range for `.debug_loc` (v0.5 M22W). Only nested scopes
    /// carry a range; parameters and function-body locals keep a function-wide
    /// expression location.
    pub scope: Option<DebugScope>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirBlock {
    pub label: BlockId,
    pub instrs: Vec<MirInstr>,
    pub terminator: Terminator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirFunction {
    pub symbol: String,
    pub params: Vec<MirParam>,
    pub ret: MirTy,
    pub blocks: Vec<MirBlock>,
    pub locals: Vec<MirLocal>,
    pub span: Span,
    pub export: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirExtern {
    pub symbol: String,
    pub params: Vec<MirTy>,
    pub ret: MirTy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirGlobal {
    pub symbol: String,
    pub ty: MirTy,
    pub init: Const,
    pub export: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirProgram {
    pub target: String,
    pub functions: Vec<MirFunction>,
    pub externs: Vec<MirExtern>,
    pub globals: Vec<MirGlobal>,
}

impl MirProgram {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            functions: Vec::new(),
            externs: Vec::new(),
            globals: Vec::new(),
        }
    }

    /// Verify the program's structural and SSA invariants.
    pub fn verify(&self) -> Vec<crate::mir::verify::VerifyError> {
        crate::mir::verify::verify_program(self)
    }

    /// Render the deterministic `.mir` text.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(".mir ");
        out.push_str(MIR_SCHEMA);
        out.push('\n');
        out.push_str(".target ");
        out.push_str(&self.target);
        out.push_str("\n\n");

        // String pool: de-duplicated and sorted by content. The symbol index
        // (`str(.LstrN)`) must match the sorted `.string` listing, so assign
        // indices after sorting rather than in first-use order.
        let mut collected: BTreeMap<&str, ()> = BTreeMap::new();
        for function in &self.functions {
            for block in &function.blocks {
                for instr in &block.instrs {
                    if let MirInstr::Const {
                        value: Const::Str(text),
                        ..
                    } = instr
                    {
                        collected.insert(text.as_str(), ());
                    }
                }
            }
        }
        let strings: BTreeMap<&str, usize> = collected
            .keys()
            .copied()
            .enumerate()
            .map(|(index, text)| (text, index))
            .collect();
        if !strings.is_empty() {
            for (index, (text, _)) in strings.iter().enumerate() {
                out.push_str(&format!(".string .Lstr{index} = {}\n", quote_string(text)));
            }
            out.push('\n');
        }

        let mut globals = self.globals.iter().collect::<Vec<_>>();
        globals.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        for global in globals {
            out.push_str(&format!(
                ".global {}{}: {} = {}\n",
                if global.export { "pub " } else { "" },
                global.symbol,
                global.ty,
                render_const(&global.init)
            ));
        }
        if !self.globals.is_empty() {
            out.push('\n');
        }

        let mut externs = self.externs.iter().collect::<Vec<_>>();
        externs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        for external in externs {
            let params = external
                .params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                ".extern {} ({params}) -> {}\n",
                external.symbol, external.ret
            ));
        }
        if !self.externs.is_empty() {
            out.push('\n');
        }

        let mut functions = self.functions.iter().collect::<Vec<_>>();
        functions.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        for (index, function) in functions.iter().enumerate() {
            render_function(&mut out, function, &strings);
            if index + 1 < functions.len() {
                out.push('\n');
            }
        }
        out
    }
}

fn render_function(out: &mut String, function: &MirFunction, strings: &BTreeMap<&str, usize>) {
    let params = function
        .params
        .iter()
        .map(|param| format!("{} v{}", param.ty, param.reg))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        ".func {}{} ({params}) -> {} {{\n",
        if function.export { "pub " } else { "" },
        function.symbol,
        function.ret
    ));

    if !function.locals.is_empty() {
        for local in &function.locals {
            out.push_str(&format!(
                "  .local slot{}: {} ; {}\n",
                local.slot, local.ty, local.name
            ));
        }
    }

    for block in &function.blocks {
        out.push_str(&format!("bb{}:\n", block.label));
        for instr in &block.instrs {
            out.push_str("  ");
            out.push_str(&render_instr(instr, strings));
            out.push('\n');
        }
        out.push_str("  ");
        out.push_str(&render_terminator(&block.terminator));
        out.push('\n');
    }
    out.push_str("}\n");
}

fn render_instr(instr: &MirInstr, strings: &BTreeMap<&str, usize>) -> String {
    match instr {
        MirInstr::Const { dst, ty, value } => {
            format!(
                "v{dst} = const {ty} {}",
                render_const_pooled(value, strings)
            )
        }
        MirInstr::Copy { dst, ty, src } => format!("v{dst} = copy {ty} v{src}"),
        MirInstr::StackAddr { dst, ty, slot } => {
            format!("v{dst} = stack_addr {ty} slot{slot}")
        }
        MirInstr::GlobalAddr { dst, ty, symbol } => {
            format!("v{dst} = global_addr {ty} {symbol}")
        }
        MirInstr::Load { dst, ty, ptr } => format!("v{dst} = load {ty} v{ptr}"),
        MirInstr::Store { ty, ptr, value } => format!("store {ty} v{ptr}, v{value}"),
        MirInstr::PtrOffset {
            dst,
            ty,
            base,
            offset,
        } => format!("v{dst} = ptr_offset {ty} v{base}, {offset}"),
        MirInstr::Binary {
            dst,
            ty,
            op,
            lhs,
            rhs,
            checked,
        } => format!(
            "v{dst} = {}{} {ty} v{lhs}, v{rhs}",
            op.name(),
            if *checked { ".checked" } else { "" }
        ),
        MirInstr::Unary { dst, ty, op, value } => format!("v{dst} = {} {ty} v{value}", op.name()),
        MirInstr::Compare {
            dst,
            ty,
            pred,
            lhs,
            rhs,
        } => format!("v{dst} = cmp.{} {ty} v{lhs}, v{rhs}", pred.name()),
        MirInstr::Cast {
            dst,
            from,
            to,
            kind,
            value,
        } => format!("v{dst} = cast.{} {from} -> {to} v{value}", kind.name()),
        MirInstr::Call {
            dst,
            symbol,
            args,
            ret,
        } => {
            let args = format_regs(args);
            match dst {
                Some(dst) => format!("v{dst} = call {symbol}({args}) -> {ret}"),
                None => format!("call {symbol}({args}) -> {ret}"),
            }
        }
        MirInstr::CallIndirect {
            dst,
            callee,
            args,
            params,
            ret,
        } => {
            let params = params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let args = format_regs(args);
            match dst {
                Some(dst) => {
                    format!("v{dst} = call_indirect fn({params}) -> {ret} v{callee}({args})")
                }
                None => format!("call_indirect fn({params}) -> {ret} v{callee}({args})"),
            }
        }
        MirInstr::StructNew { dst, ty, fields } => {
            format!("v{dst} = struct_new {ty} [{}]", format_regs(fields))
        }
        MirInstr::FieldGet {
            dst,
            ty,
            base,
            offset,
        } => format!("v{dst} = field_get {ty} v{base} + {offset}"),
        MirInstr::FieldSet {
            ty,
            base,
            offset,
            value,
        } => format!("field_set {ty} v{base} + {offset}, v{value}"),
        MirInstr::EnumNew {
            dst,
            ty,
            tag,
            payload,
        } => format!(
            "v{dst} = enum_new {ty} tag {tag} [{}]",
            format_regs(payload)
        ),
        MirInstr::EnumTag { dst, ty, value } => format!("v{dst} = enum_tag {ty} v{value}"),
        MirInstr::EnumPayload {
            dst,
            ty,
            value,
            index,
        } => format!("v{dst} = enum_payload {ty} v{value}, {index}"),
        MirInstr::ArrayNew { dst, ty, elems } => {
            format!("v{dst} = array_new {ty} [{}]", format_regs(elems))
        }
        MirInstr::ArrayLen { dst, ty, array } => {
            format!("v{dst} = array_len {ty} v{array}")
        }
        MirInstr::ArrayGet {
            dst,
            ty,
            array,
            index,
        } => format!("v{dst} = array_get {ty} v{array}, v{index}"),
        MirInstr::ArraySet {
            ty,
            array,
            index,
            value,
        } => format!("array_set {ty} v{array}, v{index}, v{value}"),
        MirInstr::MemCopy { dst, src, len } => {
            format!("memcpy v{dst}, v{src}, v{len}")
        }
        MirInstr::MemMove { dst, src, len } => {
            format!("memmove v{dst}, v{src}, v{len}")
        }
        MirInstr::MemSet { dst, value, len } => {
            format!("memset v{dst}, v{value}, v{len}")
        }
        MirInstr::RuntimeCall {
            dst,
            symbol,
            args,
            ret,
        } => {
            let args = format_regs(args);
            match dst {
                Some(dst) => format!("v{dst} = runtime_call {symbol}({args}) -> {ret}"),
                None => format!("runtime_call {symbol}({args}) -> {ret}"),
            }
        }
        MirInstr::SourceLoc { span } => format!(
            "source_loc {}:{}..{}:{}",
            span.start.line, span.start.column, span.end.line, span.end.column
        ),
    }
}

fn render_terminator(term: &Terminator) -> String {
    match term {
        Terminator::Goto(target) => format!("br bb{target}"),
        Terminator::CondBr {
            cond,
            then_block,
            else_block,
        } => format!("cond_br v{cond}, bb{then_block}, bb{else_block}"),
        Terminator::Switch {
            value,
            default,
            cases,
        } => {
            let mut text = format!("switch v{value}, bb{default} [");
            for (index, (case, target)) in cases.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                text.push_str(&format!("{case} => bb{target}"));
            }
            text.push(']');
            text
        }
        Terminator::Return(value) => match value {
            Some(value) => format!("return v{value}"),
            None => "return".to_string(),
        },
        Terminator::Unreachable => "unreachable".to_string(),
    }
}

fn format_regs(regs: &[VReg]) -> String {
    regs.iter()
        .map(|reg| format!("v{reg}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_const(value: &Const) -> String {
    match value {
        Const::Int(value) => value.to_string(),
        Const::UInt(value) => value.to_string(),
        Const::Float32(bits) => format!("f32:0x{bits:08x}"),
        Const::Float64(bits) => format!("f64:0x{bits:016x}"),
        Const::Bool(value) => value.to_string(),
        Const::Char(value) => format!("'{}'", escape_char(*value)),
        Const::Str(text) => quote_string(text),
        Const::Unit => "unit".to_string(),
    }
}

fn render_const_pooled(value: &Const, strings: &BTreeMap<&str, usize>) -> String {
    match value {
        Const::Str(text) => {
            let index = strings.get(text.as_str()).copied().unwrap_or(0);
            format!("str(.Lstr{index})")
        }
        other => render_const(other),
    }
}

fn quote_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            ch if ch.is_control() => out.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn escape_char(ch: char) -> String {
    match ch {
        '\'' => "\\'".to_string(),
        '\\' => "\\\\".to_string(),
        '\n' => "\\n".to_string(),
        '\r' => "\\r".to_string(),
        '\t' => "\\t".to_string(),
        ch if ch.is_control() => format!("\\u{{{:x}}}", ch as u32),
        ch => ch.to_string(),
    }
}

pub mod binary;
pub mod parse;
pub mod verify;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_program_is_deterministic() {
        let program = MirProgram::new("x86_64-unknown-linux-gnu");
        let first = program.render();
        let second = program.render();
        assert_eq!(first, second);
        assert!(first.starts_with(".mir mir-v1\n.target x86_64-unknown-linux-gnu\n"));
    }

    #[test]
    fn strings_are_sorted_and_deduplicated() {
        let mut program = MirProgram::new("x86_64-unknown-linux-gnu");
        program.functions.push(MirFunction {
            symbol: "tess_fn_main".to_string(),
            params: Vec::new(),
            ret: MirTy::Unit,
            blocks: vec![MirBlock {
                label: 0,
                instrs: vec![
                    MirInstr::Const {
                        dst: 0,
                        ty: MirTy::String,
                        value: Const::Str("b".to_string()),
                    },
                    MirInstr::Const {
                        dst: 1,
                        ty: MirTy::String,
                        value: Const::Str("a".to_string()),
                    },
                    MirInstr::Const {
                        dst: 2,
                        ty: MirTy::String,
                        value: Const::Str("b".to_string()),
                    },
                ],
                terminator: Terminator::Return(None),
            }],
            locals: Vec::new(),
            span: Span::default(),
            export: false,
        });
        let text = program.render();
        let a = text.find(".Lstr0 = \"a\"").expect("a");
        let b = text.find(".Lstr1 = \"b\"").expect("b");
        assert!(a < b);
        assert!(!text.contains(".Lstr2"));
    }
}
