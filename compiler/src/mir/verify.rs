//! MIR verifier (M18).
//!
//! The verifier runs after lowering and after every optimisation pass. A
//! failure is an internal compiler error (exit code 2), never a user
//! diagnostic. Checks implemented here:
//!
//! 1. every virtual register has exactly one definition;
//! 2. every definition dominates every use (parameters are defined at entry);
//! 3. every basic block has exactly one terminator (structurally guaranteed);
//! 4. all branch targets exist;
//! 5. operand/result types are consistent for the typed instructions;
//! 6. direct calls to known functions/externals match their signatures.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::mir::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub function: String,
    pub message: String,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.function, self.message)
    }
}

/// Verify every function in `program`, returning deterministically ordered
/// errors (empty means success).
pub fn verify_program(program: &MirProgram) -> Vec<VerifyError> {
    let mut signatures: BTreeMap<String, (Vec<MirTy>, MirTy)> = BTreeMap::new();
    for function in &program.functions {
        signatures.insert(
            function.symbol.clone(),
            (
                function
                    .params
                    .iter()
                    .map(|param| param.ty.clone())
                    .collect(),
                function.ret.clone(),
            ),
        );
    }
    for external in &program.externs {
        signatures.insert(
            external.symbol.clone(),
            (external.params.clone(), external.ret.clone()),
        );
    }

    let mut errors = Vec::new();
    for function in &program.functions {
        verify_function(function, &signatures, &mut errors);
    }
    errors.sort_by(|a, b| {
        a.function
            .cmp(&b.function)
            .then_with(|| a.message.cmp(&b.message))
    });
    errors.dedup();
    errors
}

struct DefInfo {
    ty: MirTy,
    block: usize,
    /// `None` for parameters (defined before the first instruction).
    instr: Option<usize>,
}

fn verify_function(
    function: &MirFunction,
    signatures: &BTreeMap<String, (Vec<MirTy>, MirTy)>,
    errors: &mut Vec<VerifyError>,
) {
    let mut push = |message: String| {
        errors.push(VerifyError {
            function: function.symbol.clone(),
            message,
        })
    };

    if function.blocks.is_empty() {
        push("function has no basic blocks".to_string());
        return;
    }

    // Block labels must be unique and indexable.
    let mut label_to_index: HashMap<BlockId, usize> = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        if label_to_index.insert(block.label, index).is_some() {
            push(format!("duplicate block label bb{}", block.label));
        }
    }

    // Definitions: parameters first, then instruction results.
    let mut defs: HashMap<VReg, DefInfo> = HashMap::new();
    for param in &function.params {
        if defs.contains_key(&param.reg) {
            push(format!(
                "virtual register v{} is defined more than once",
                param.reg
            ));
            continue;
        }
        defs.insert(
            param.reg,
            DefInfo {
                ty: param.ty.clone(),
                block: 0,
                instr: None,
            },
        );
    }
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (instr_index, instr) in block.instrs.iter().enumerate() {
            if let Some((dst, ty)) = instr.dst() {
                if defs.contains_key(&dst) {
                    push(format!(
                        "virtual register v{dst} is defined more than once (bb{})",
                        block.label
                    ));
                    continue;
                }
                defs.insert(
                    dst,
                    DefInfo {
                        ty,
                        block: block_index,
                        instr: Some(instr_index),
                    },
                );
            }
        }
    }

    // Type checks and use collection.
    for block in &function.blocks {
        for instr in &block.instrs {
            check_instr_types(instr, &defs, signatures, &mut push);
        }
    }

    // Terminator checks and CFG construction.
    let mut successors: Vec<Vec<usize>> = vec![Vec::new(); function.blocks.len()];
    for (index, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            match label_to_index.get(&target) {
                Some(target_index) => successors[index].push(*target_index),
                None => push(format!(
                    "branch target bb{target} does not exist (from bb{})",
                    block.label
                )),
            }
        }
        check_terminator_types(&block.terminator, function, &defs, &mut push);
    }

    // Dominators (iterative data-flow; deterministic).
    let dominators = compute_dominators(&successors);

    // Dominance of every use by its defining instruction.
    for (block_index, block) in function.blocks.iter().enumerate() {
        if !dominators[block_index].contains(&0) && block_index != 0 {
            // Unreachable from entry: still require definitions to exist.
            for instr in &block.instrs {
                for use_reg in instr.uses() {
                    if !defs.contains_key(&use_reg) {
                        push(format!("use of undefined virtual register v{use_reg}"));
                    }
                }
            }
            for use_reg in block.terminator.uses() {
                if !defs.contains_key(&use_reg) {
                    push(format!("use of undefined virtual register v{use_reg}"));
                }
            }
            continue;
        }
        for (instr_index, instr) in block.instrs.iter().enumerate() {
            for use_reg in instr.uses() {
                check_use(
                    use_reg,
                    block_index,
                    instr_index,
                    &defs,
                    &dominators,
                    &mut push,
                );
            }
        }
        for use_reg in block.terminator.uses() {
            check_use(
                use_reg,
                block_index,
                block.instrs.len(),
                &defs,
                &dominators,
                &mut push,
            );
        }
    }
}

fn check_use(
    use_reg: VReg,
    block: usize,
    instr: usize,
    defs: &HashMap<VReg, DefInfo>,
    dominators: &[HashSet<usize>],
    push: &mut impl FnMut(String),
) {
    let Some(def) = defs.get(&use_reg) else {
        push(format!("use of undefined virtual register v{use_reg}"));
        return;
    };
    if def.block == block {
        let defined_before = match def.instr {
            None => true,
            Some(def_instr) => def_instr < instr,
        };
        if !defined_before {
            push(format!(
                "virtual register v{use_reg} is used before its definition in the same block"
            ));
        }
        return;
    }
    if !dominators[block].contains(&def.block) {
        push(format!(
            "definition of v{use_reg} does not dominate its use in bb{block}"
        ));
    }
}

fn compute_dominators(successors: &[Vec<usize>]) -> Vec<HashSet<usize>> {
    let count = successors.len();
    if count == 0 {
        return Vec::new();
    }
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (from, targets) in successors.iter().enumerate() {
        for &to in targets {
            predecessors[to].push(from);
        }
    }

    let all: HashSet<usize> = (0..count).collect();
    let mut dominators: Vec<HashSet<usize>> = vec![all.clone(); count];
    dominators[0] = HashSet::from([0]);

    let mut changed = true;
    while changed {
        changed = false;
        for block in 1..count {
            let mut new_set: Option<HashSet<usize>> = None;
            for &pred in &predecessors[block] {
                new_set = Some(match new_set {
                    None => dominators[pred].clone(),
                    Some(current) => current.intersection(&dominators[pred]).copied().collect(),
                });
            }
            let mut new_set = match new_set {
                Some(set) => set,
                None => {
                    // Unreachable block: only itself.
                    HashSet::from([block])
                }
            };
            new_set.insert(block);
            if new_set != dominators[block] {
                dominators[block] = new_set;
                changed = true;
            }
        }
    }
    dominators
}

fn operand_type(defs: &HashMap<VReg, DefInfo>, reg: VReg) -> Option<MirTy> {
    defs.get(&reg).map(|def| def.ty.clone())
}

fn check_instr_types(
    instr: &MirInstr,
    defs: &HashMap<VReg, DefInfo>,
    signatures: &BTreeMap<String, (Vec<MirTy>, MirTy)>,
    push: &mut impl FnMut(String),
) {
    match instr {
        MirInstr::Copy { dst, ty, src } => {
            if let Some(src_ty) = operand_type(defs, *src) {
                if &src_ty != ty {
                    push(format!(
                        "copy into v{dst}: source has type {src_ty}, expected {ty}"
                    ));
                }
            }
        }
        MirInstr::Load { dst, ty, ptr } => {
            if let Some(ptr_ty) = operand_type(defs, *ptr) {
                // M21A unsafe intrinsics carry raw addresses as `Int`; the
                // typed pointer form remains valid for regular lowering.
                if ptr_ty != MirTy::ptr(ty.clone()) && ptr_ty != MirTy::I64 {
                    push(format!(
                        "load into v{dst}: pointer has type {ptr_ty}, expected ptr<{ty}> or i64"
                    ));
                }
            }
        }
        MirInstr::Store { ty, ptr, value } => {
            if let Some(ptr_ty) = operand_type(defs, *ptr) {
                if ptr_ty != MirTy::ptr(ty.clone()) && ptr_ty != MirTy::I64 {
                    push(format!("store through {ptr_ty}, expected ptr<{ty}> or i64"));
                }
            }
            if let Some(value_ty) = operand_type(defs, *value) {
                if &value_ty != ty {
                    push(format!("store value has type {value_ty}, expected {ty}"));
                }
            }
        }
        MirInstr::PtrOffset { base, .. } => {
            if let Some(base_ty) = operand_type(defs, *base) {
                if !base_ty.is_integer() && !matches!(base_ty, MirTy::Ptr(_)) {
                    push(format!("ptr_offset base has non-pointer type {base_ty}"));
                }
            }
        }
        MirInstr::Binary {
            dst, ty, lhs, rhs, ..
        } => {
            if !ty.is_integer() && !ty.is_float() {
                push(format!("binary v{dst} has non-numeric type {ty}"));
            }
            if let Some(lhs_ty) = operand_type(defs, *lhs) {
                if &lhs_ty != ty {
                    push(format!(
                        "binary v{dst}: lhs has type {lhs_ty}, expected {ty}"
                    ));
                }
            }
            if let Some(rhs_ty) = operand_type(defs, *rhs) {
                if &rhs_ty != ty {
                    push(format!(
                        "binary v{dst}: rhs has type {rhs_ty}, expected {ty}"
                    ));
                }
            }
        }
        MirInstr::Unary { dst, ty, value, .. } => {
            if let Some(value_ty) = operand_type(defs, *value) {
                if &value_ty != ty {
                    push(format!(
                        "unary v{dst}: operand has type {value_ty}, expected {ty}"
                    ));
                }
            }
        }
        MirInstr::Compare {
            dst, ty, lhs, rhs, ..
        } => {
            if !ty.is_integer() && !ty.is_float() && !matches!(ty, MirTy::Bool | MirTy::Char) {
                push(format!("compare v{dst} has non-scalar operand type {ty}"));
            }
            for (label, reg) in [("lhs", lhs), ("rhs", rhs)] {
                if let Some(operand) = operand_type(defs, *reg) {
                    if &operand != ty {
                        push(format!(
                            "compare v{dst}: {label} has type {operand}, expected {ty}"
                        ));
                    }
                }
            }
        }
        MirInstr::Cast {
            dst,
            from,
            to,
            value,
            ..
        } => {
            if let Some(value_ty) = operand_type(defs, *value) {
                if &value_ty != from {
                    push(format!(
                        "cast v{dst}: operand has type {value_ty}, expected {from}"
                    ));
                }
            }
            if to == from {
                push(format!(
                    "cast v{dst}: source and destination types are both {to}"
                ));
            }
        }
        MirInstr::Call {
            dst,
            symbol,
            args,
            ret,
        } => {
            if let Some((params, signature_ret)) = signatures.get(symbol) {
                if params.len() != args.len() {
                    push(format!(
                        "call to `{symbol}` passes {} argument(s), expected {}",
                        args.len(),
                        params.len()
                    ));
                }
                for (index, (arg, param)) in args.iter().zip(params.iter()).enumerate() {
                    if let Some(arg_ty) = operand_type(defs, *arg) {
                        if &arg_ty != param {
                            push(format!(
                                "call to `{symbol}` argument {index} has type {arg_ty}, expected {param}"
                            ));
                        }
                    }
                }
                if signature_ret != ret {
                    push(format!(
                        "call to `{symbol}` returns {signature_ret}, instruction says {ret}"
                    ));
                }
            }
            if let Some(dst) = dst {
                if matches!(ret, MirTy::Unit) {
                    push(format!(
                        "call to `{symbol}` produces v{dst} but returns unit"
                    ));
                }
            }
        }
        MirInstr::CallIndirect {
            dst: _,
            callee,
            args,
            params,
            ret,
        } => {
            if let Some(callee_ty) = operand_type(defs, *callee) {
                let expected = MirTy::FnPtr(params.clone(), Box::new(ret.clone()));
                if callee_ty != expected {
                    push(format!(
                        "call_indirect callee has type {callee_ty}, expected {expected}"
                    ));
                }
            }
            if params.len() != args.len() {
                push(format!(
                    "call_indirect passes {} argument(s), expected {}",
                    args.len(),
                    params.len()
                ));
            }
        }
        MirInstr::FieldGet { ty, base, .. } => {
            if let Some(base_ty) = operand_type(defs, *base) {
                if !matches!(base_ty, MirTy::Ptr(_)) {
                    push(format!("field_get base has non-pointer type {base_ty}"));
                }
            }
            if matches!(ty, MirTy::Unit) {
                push("field_get produces unit".to_string());
            }
        }
        MirInstr::FieldSet {
            base, value, ty, ..
        } => {
            if let Some(base_ty) = operand_type(defs, *base) {
                if !matches!(base_ty, MirTy::Ptr(_)) {
                    push(format!("field_set base has non-pointer type {base_ty}"));
                }
            }
            if let Some(value_ty) = operand_type(defs, *value) {
                if &value_ty != ty {
                    push(format!(
                        "field_set value has type {value_ty}, expected {ty}"
                    ));
                }
            }
        }
        MirInstr::ArrayGet {
            ty, array, index, ..
        } => {
            if let Some(array_ty) = operand_type(defs, *array) {
                // Accept both `[T]` and `[T; N]` with the same element type.
                let ok = matches!(&array_ty, MirTy::Ptr(inner)
                    if matches!(inner.as_ref(), MirTy::Array(elem) if elem.as_ref() == ty)
                        || matches!(inner.as_ref(), MirTy::ArrayN(elem, _) if elem.as_ref() == ty));
                if !ok {
                    push(format!(
                        "array_get array has type {array_ty}, expected ptr<[{ty}]>"
                    ));
                }
            }
            if let Some(index_ty) = operand_type(defs, *index) {
                if !index_ty.is_integer() {
                    push(format!("array_get index has non-integer type {index_ty}"));
                }
            }
        }
        MirInstr::ArraySet {
            ty,
            array,
            index,
            value,
        } => {
            if let Some(index_ty) = operand_type(defs, *index) {
                if !index_ty.is_integer() {
                    push(format!("array_set index has non-integer type {index_ty}"));
                }
            }
            if let Some(value_ty) = operand_type(defs, *value) {
                if &value_ty != ty {
                    push(format!(
                        "array_set value has type {value_ty}, expected {ty}"
                    ));
                }
            }
            if let Some(array_ty) = operand_type(defs, *array) {
                if !matches!(array_ty, MirTy::Ptr(_)) {
                    push(format!("array_set array has non-pointer type {array_ty}"));
                }
            }
        }
        MirInstr::ArrayLen { dst: _, array, .. } => {
            if let Some(array_ty) = operand_type(defs, *array) {
                if !matches!(array_ty, MirTy::Ptr(_)) {
                    push(format!("array_len array has non-pointer type {array_ty}"));
                }
            }
        }
        MirInstr::EnumPayload { value, .. } => {
            if let Some(value_ty) = operand_type(defs, *value) {
                if !matches!(value_ty, MirTy::Ptr(_)) {
                    push(format!(
                        "enum_payload value has non-pointer type {value_ty}"
                    ));
                }
            }
        }
        MirInstr::EnumTag { value, .. } => {
            if let Some(value_ty) = operand_type(defs, *value) {
                if !matches!(value_ty, MirTy::Ptr(_)) {
                    push(format!("enum_tag value has non-pointer type {value_ty}"));
                }
            }
        }
        MirInstr::MemCopy { dst, src, len } | MirInstr::MemMove { dst, src, len } => {
            for (label, reg) in [("destination", *dst), ("source", *src), ("length", *len)] {
                if let Some(ty) = operand_type(defs, reg) {
                    if !ty.is_integer() && !matches!(ty, MirTy::Ptr(_)) {
                        push(format!("{label} has non-address type {ty}"));
                    }
                }
            }
        }
        MirInstr::MemSet { dst, value, len } => {
            for (label, reg) in [("destination", *dst), ("value", *value), ("length", *len)] {
                if let Some(ty) = operand_type(defs, reg) {
                    if !ty.is_integer() && !matches!(ty, MirTy::Ptr(_)) {
                        push(format!("{label} has non-integer type {ty}"));
                    }
                }
            }
        }
        MirInstr::Const { .. }
        | MirInstr::StackAddr { .. }
        | MirInstr::GlobalAddr { .. }
        | MirInstr::StructNew { .. }
        | MirInstr::EnumNew { .. }
        | MirInstr::ArrayNew { .. }
        | MirInstr::RuntimeCall { .. }
        | MirInstr::SourceLoc { .. } => {}
    }
}

fn check_terminator_types(
    term: &Terminator,
    function: &MirFunction,
    defs: &HashMap<VReg, DefInfo>,
    push: &mut impl FnMut(String),
) {
    match term {
        Terminator::CondBr { cond, .. } => {
            if let Some(cond_ty) = operand_type(defs, *cond) {
                if cond_ty != MirTy::Bool {
                    push(format!(
                        "conditional branch has non-bool condition {cond_ty}"
                    ));
                }
            }
        }
        Terminator::Switch { value, .. } => {
            if let Some(value_ty) = operand_type(defs, *value) {
                if !value_ty.is_integer() {
                    push(format!("switch has non-integer value {value_ty}"));
                }
            }
        }
        Terminator::Return(value) => match (value, &function.ret) {
            (None, MirTy::Unit) => {}
            (None, ret) => push(format!("function returns {ret} but returns no value")),
            (Some(value), ret) => {
                if let Some(value_ty) = operand_type(defs, *value) {
                    if &value_ty != ret {
                        push(format!("return value has type {value_ty}, expected {ret}"));
                    }
                }
            }
        },
        Terminator::Goto(_) | Terminator::Unreachable => {}
    }
}
