//! M22H/M22R: plugin bridge code generation (Linux x86-64 and Windows x64).
//!
//! Replaces the generated C bridge with MIR functions appended to the host
//! program:
//!
//! ```text
//! typed AST -> MIR (host + plugin source in static mode)
//!           -> bridge MIR (per export) -> self-hosted assembler
//!           -> tess-link + libtessrt.a
//! ```
//!
//! * Static plugins call the bundled plugin function directly behind a
//!   `setjmp(*tess_ffi_jmp_buffer())` panic boundary and wrap the value with
//!   `tess_abi_result_ok`.
//! * Dynamic plugins resolve the C ABI wrapper through
//!   `tess_plugin_open`/`tess_plugin_symbol`, marshal borrowed strings/slices
//!   as `{data, len}` register pairs, call it indirectly, and turn a non-zero
//!   `TessStatus` into the error `Result` built from `tess_abi_last_error`.
//!
//! `TessStrView`/`TessSliceView` are 16-byte aggregates that MIR cannot
//! return; small hand-written assembly helpers copy their fields into caller
//! stack slots instead. Linux passes them in `rax:rdx`; on Win64 (M22R) the
//! views are passed by reference, so the bridge allocates a 16-byte
//! `{data, len}` block per call and releases it afterwards, and the helper
//! variants use `rcx`/`rdx`/`r8` with Win64 shadow space.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::abi::{self, AbiTy, ExportInfo};
use crate::codegen::BuildError;
use crate::mir::{
    BlockId, CastKind, CmpPred, Const, MirBlock, MirFunction, MirGlobal, MirInstr, MirLocal,
    MirParam, MirProgram, MirTy, SlotId, Terminator, VReg,
};
use crate::plugin::{self, PluginMode, PluginSpec};
use crate::span::Span;
use crate::ty::{FloatTy, IntTy};

/// Plugin build request carried on [`crate::codegen::CodegenOptions`].
#[derive(Debug, Clone)]
pub struct PluginBuild {
    pub mode: PluginMode,
    pub specs: Vec<PluginSpec>,
}

/// Interned C strings for the bridge's `.rodata` section.
#[derive(Default)]
struct Strings {
    texts: Vec<String>,
    labels: HashMap<String, String>,
}

impl Strings {
    fn intern(&mut self, text: &str) -> String {
        if let Some(label) = self.labels.get(text) {
            return label.clone();
        }
        let label = format!(".Ltess_bridge_str_{}", self.texts.len());
        self.texts.push(text.to_string());
        self.labels.insert(text.to_string(), label.clone());
        label
    }

    fn render(&self) -> String {
        if self.texts.is_empty() {
            return String::new();
        }
        let mut out = String::from("\n\t.section .rodata\n");
        for (index, text) in self.texts.iter().enumerate() {
            let _ = writeln!(out, ".Ltess_bridge_str_{index}:");
            out.push_str("\t.byte ");
            for (position, byte) in text.as_bytes().iter().enumerate() {
                if position > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{byte}");
            }
            if !text.is_empty() {
                out.push_str(", ");
            }
            out.push_str("0\n");
        }
        out
    }
}

/// Append bridge functions for every plugin export that the host actually
/// calls and return the extra assembly (helpers + `.rodata` strings).
pub(crate) fn append(
    module: &mut MirProgram,
    build: &PluginBuild,
    span: Span,
    windows: bool,
) -> Result<String, BuildError> {
    let calls = collect_calls(module);
    let mut strings = Strings::default();
    let mut extra = String::new();
    let mut specs: Vec<&PluginSpec> = build.specs.iter().collect();
    specs.sort_by(|left, right| left.alias.cmp(&right.alias));

    let mut functions: Vec<MirFunction> = Vec::new();
    let mut globals: Vec<MirGlobal> = Vec::new();
    let mut used_dynamic = false;

    for spec in specs {
        let mut exports: Vec<&ExportInfo> = spec.contract.exports.iter().collect();
        exports.sort_by(|left, right| left.tess_name.cmp(&right.tess_name));
        for export in exports {
            let symbol = plugin::bridge_symbol(&spec.alias, &export.tess_name);
            let Some((arg_types, ret_ty)) = calls.get(&symbol) else {
                // No host call site: nothing to link against.
                continue;
            };
            // v0.6.11: bridge kind follows the per-spec mode so a plugin can
            // mix `export = "static"` and `export = "dynamic"` dependencies.
            let mode = spec.mode;
            let bridge = match mode {
                PluginMode::Static => {
                    build_static_bridge(module, spec, export, &symbol, arg_types, ret_ty, span)?
                }
                PluginMode::Dynamic => {
                    used_dynamic = true;
                    build_dynamic_bridge(
                        spec,
                        export,
                        &symbol,
                        arg_types,
                        ret_ty,
                        span,
                        &mut strings,
                        &mut globals,
                        windows,
                    )?
                }
            };
            functions.push(bridge);
        }
    }

    if functions.is_empty() {
        return Ok(String::new());
    }

    module.globals.extend(globals);
    module.functions.extend(functions);
    if used_dynamic {
        extra.push_str(if windows {
            BRIDGE_HELPERS_WINDOWS
        } else {
            BRIDGE_HELPERS
        });
    }
    extra.push_str(&strings.render());
    Ok(extra)
}

// ---------------------------------------------------------------------------
// Static bridge
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_static_bridge(
    module: &MirProgram,
    spec: &PluginSpec,
    export: &ExportInfo,
    symbol: &str,
    arg_types: &[MirTy],
    ret_ty: &MirTy,
    span: Span,
) -> Result<MirFunction, BuildError> {
    let internal = find_internal(module, spec, &export.tess_name).ok_or_else(|| {
        BuildError::Message(format!(
            "E4008: static plugin `{}` export `{}` was not lowered to MIR (`tess_fn_{}::{}`)",
            spec.alias, export.tess_name, spec.source_key, export.tess_name
        ))
    })?;
    let internal_params: Vec<MirTy> = internal
        .params
        .iter()
        .map(|param| param.ty.clone())
        .collect();
    let internal_ret = internal.ret.clone();
    let internal_symbol = internal.symbol.clone();
    if internal_params.len() != arg_types.len() {
        return Err(BuildError::Message(format!(
            "E4008: static bridge `{}` has {} host argument(s) but `{}` takes {}",
            symbol,
            arg_types.len(),
            internal_symbol,
            internal_params.len()
        )));
    }

    let params = arg_types
        .iter()
        .enumerate()
        .map(|(index, ty)| (format!("arg{index}"), ty.clone()))
        .collect();
    let mut builder = Builder::new(symbol, params, ret_ty.clone(), span, false);

    // Panic boundary shared with the M22G cdylib wrappers.
    let buffer = builder.call("tess_ffi_jmp_buffer", Vec::new(), MirTy::ptr(MirTy::U8));
    let jump = builder.call("setjmp", vec![buffer], MirTy::I32);
    let zero = builder.const_i32(0);
    let panicking = builder.compare(MirTy::I32, CmpPred::Ne, jump, zero);
    let panic_block = builder.new_block();
    let body_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: panicking,
        then_block: panic_block,
        else_block: body_block,
    });
    builder.switch(panic_block);
    let panic_result = builder.call("tess_plugin_panic_result", Vec::new(), MirTy::I64);
    let panic_return = builder.cast_if(panic_result, &MirTy::I64, ret_ty);
    builder.terminate(Terminator::Return(Some(panic_return)));

    builder.switch(body_block);
    builder.call_unit("tess_ffi_guard_arm", Vec::new());
    let mut call_args = Vec::new();
    for (index, param) in internal_params.iter().enumerate() {
        let value = builder.function.params[index].reg;
        call_args.push(builder.cast_if(value, &arg_types[index], param));
    }

    let result_export = matches!(export.ret, AbiTy::Result(_, _));
    let value = if internal_ret == MirTy::Unit {
        builder.call_unit(&internal_symbol, call_args);
        None
    } else {
        let dst = builder.call(&internal_symbol, call_args, internal_ret.clone());
        Some((dst, internal_ret))
    };
    builder.call_unit("tess_ffi_guard_disarm", Vec::new());

    if result_export {
        let (value, value_ty) = value.ok_or_else(|| {
            BuildError::Message(format!(
                "E4008: plugin export `{}.{}` returns Result but the MIR function returns Unit",
                spec.alias, export.tess_name
            ))
        })?;
        let returned = builder.cast_if(value, &value_ty, ret_ty);
        builder.terminate(Terminator::Return(Some(returned)));
        return Ok(builder.function);
    }

    let zero = builder.const_i64(0);
    let one = builder.const_i64(1);
    let ok = match &export.ret {
        AbiTy::Unit => builder.call("tess_abi_result_ok", vec![zero, zero], MirTy::I64),
        other => {
            let (value, value_ty) = value.ok_or_else(|| {
                BuildError::Message(format!(
                    "E4008: plugin export `{}.{}` has no value to wrap",
                    spec.alias, export.tess_name
                ))
            })?;
            let payload = payload_to_i64(&mut builder, other, &value_ty, value);
            builder.call("tess_abi_result_ok", vec![payload, one], MirTy::I64)
        }
    };
    let returned = builder.cast_if(ok, &MirTy::I64, ret_ty);
    builder.terminate(Terminator::Return(Some(returned)));
    Ok(builder.function)
}

fn find_internal<'a>(
    module: &'a MirProgram,
    spec: &PluginSpec,
    name: &str,
) -> Option<&'a MirFunction> {
    let exact = format!("tess_fn_{}::{}", spec.source_key, name);
    if let Some(function) = module
        .functions
        .iter()
        .find(|function| function.symbol == exact)
    {
        return Some(function);
    }
    let suffix = format!("::{name}");
    module.functions.iter().find(|function| {
        function.symbol.starts_with("tess_fn_")
            && function.symbol.ends_with(&suffix)
            && function.symbol.contains(&spec.source_key)
    })
}

// ---------------------------------------------------------------------------
// Dynamic bridge
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_dynamic_bridge(
    spec: &PluginSpec,
    export: &ExportInfo,
    symbol: &str,
    arg_types: &[MirTy],
    ret_ty: &MirTy,
    span: Span,
    strings: &mut Strings,
    globals: &mut Vec<MirGlobal>,
    windows: bool,
) -> Result<MirFunction, BuildError> {
    let path = spec.lib_path.as_ref().ok_or_else(|| {
        BuildError::Message(format!(
            "E4008: dynamic plugin `{}` has no built library path; run `build` instead of an emit-only step",
            spec.alias
        ))
    })?;
    if export.params.len() != arg_types.len() {
        return Err(BuildError::Message(format!(
            "E4008: dynamic bridge `{}` has {} host argument(s) but the contract declares {}",
            symbol,
            arg_types.len(),
            export.params.len()
        )));
    }

    let handle_symbol = format!(
        "tess_bridge_{}_{}_handle",
        sanitize(&spec.alias),
        sanitize(&export.tess_name)
    );
    let cache_symbol = format!(
        "tess_bridge_{}_{}_symbol",
        sanitize(&spec.alias),
        sanitize(&export.tess_name)
    );
    globals.push(MirGlobal {
        symbol: handle_symbol.clone(),
        ty: MirTy::I64,
        init: Const::Int(0),
        export: false,
    });
    globals.push(MirGlobal {
        symbol: cache_symbol.clone(),
        ty: MirTy::I64,
        init: Const::Int(0),
        export: false,
    });

    let alias_label = strings.intern(&spec.alias);
    let path_label = strings.intern(&path.to_string_lossy());
    let hash_label = strings.intern(&spec.contract.hash);
    let sha_label = spec.sha256.as_ref().map(|digest| strings.intern(digest));
    let name_label = strings.intern(&export.symbol);
    let last_error_label = strings.intern("tess_abi_last_error");
    let string_release_label = strings.intern("tess_abi_string_release");
    let array_release_label = strings.intern("tess_abi_array_release");

    let params = arg_types
        .iter()
        .enumerate()
        .map(|(index, ty)| (format!("arg{index}"), ty.clone()))
        .collect();
    let mut builder = Builder::new(symbol, params, ret_ty.clone(), span, false);
    let handle_addr = builder.global_i64(&handle_symbol);
    let cache_addr = builder.global_i64(&cache_symbol);

    let handle = builder.load(MirTy::I64, handle_addr);
    let zero = builder.const_i64(0);
    let missing = builder.compare(MirTy::I64, CmpPred::Eq, handle, zero);
    let open_block = builder.new_block();
    let symbol_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: missing,
        then_block: open_block,
        else_block: symbol_block,
    });

    builder.switch(open_block);
    let alias_ptr = builder.global_ptr(&alias_label);
    let path_ptr = builder.global_ptr(&path_label);
    let version = builder.const_i64(spec.contract.abi_version);
    let hash_ptr = builder.global_ptr(&hash_label);
    let sha_ptr = match &sha_label {
        Some(label) => builder.global_ptr(label),
        None => builder.const_i64(0),
    };
    let opened = builder.call(
        "tess_plugin_open",
        vec![alias_ptr, path_ptr, version, hash_ptr, sha_ptr],
        MirTy::I64,
    );
    builder.store(MirTy::I64, handle_addr, opened);
    let zero = builder.const_i64(0);
    let failed = builder.compare(MirTy::I64, CmpPred::Eq, opened, zero);
    let fail_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: failed,
        then_block: fail_block,
        else_block: symbol_block,
    });

    builder.switch(symbol_block);
    let cached = builder.load(MirTy::I64, cache_addr);
    let zero = builder.const_i64(0);
    let unresolved = builder.compare(MirTy::I64, CmpPred::Eq, cached, zero);
    let resolve_block = builder.new_block();
    let call_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: unresolved,
        then_block: resolve_block,
        else_block: call_block,
    });

    builder.switch(resolve_block);
    let handle = builder.load(MirTy::I64, handle_addr);
    let name_ptr = builder.global_ptr(&name_label);
    let resolved = builder.call("tess_plugin_symbol", vec![handle, name_ptr], MirTy::I64);
    builder.store(MirTy::I64, cache_addr, resolved);
    let zero = builder.const_i64(0);
    let missing = builder.compare(MirTy::I64, CmpPred::Eq, resolved, zero);
    builder.terminate(Terminator::CondBr {
        cond: missing,
        then_block: fail_block,
        else_block: call_block,
    });

    builder.switch(fail_block);
    let error_result = builder.call("tess_plugin_error_result", Vec::new(), MirTy::I64);
    let returned = builder.cast_if(error_result, &MirTy::I64, ret_ty);
    builder.terminate(Terminator::Return(Some(returned)));

    builder.switch(call_block);
    let mut call_args: Vec<VReg> = Vec::new();
    let mut call_arg_types: Vec<MirTy> = Vec::new();
    // Win64 passes 16-byte `TessStrView`/`TessSliceView` aggregates by
    // reference. Each view is carried in a 16-byte heap block for the call and
    // released once the wrapper has copied it (`view_frees`).
    let mut view_frees: Vec<VReg> = Vec::new();
    for (index, param) in export.params.iter().enumerate() {
        let value = builder.function.params[index].reg;
        let ty = &arg_types[index];
        match &param.ty {
            AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => {
                call_args.push(value);
                call_arg_types.push(ty.clone());
            }
            AbiTy::StrRef => {
                let string = load_string(&mut builder, value, ty).ok_or_else(|| {
                    BuildError::Message(format!(
                        "E4008: dynamic bridge `{symbol}` cannot marshal `&String` parameter `{}` (type {ty})",
                        param.name
                    ))
                })?;
                let (data, len) = string_fields(&mut builder, string);
                if windows {
                    let view = make_windows_view(&mut builder, data, len, &mut view_frees);
                    call_args.push(view);
                    call_arg_types.push(MirTy::ptr(MirTy::ptr(MirTy::U8)));
                } else {
                    call_args.push(data);
                    call_arg_types.push(MirTy::I64);
                    call_args.push(len);
                    call_arg_types.push(MirTy::I64);
                }
            }
            AbiTy::Slice(_) => {
                let array = load_array(&mut builder, value, ty).ok_or_else(|| {
                    BuildError::Message(format!(
                        "E4008: dynamic bridge `{symbol}` cannot marshal slice parameter `{}` (type {ty})",
                        param.name
                    ))
                })?;
                let (data, len) = array_fields(&mut builder, array);
                if windows {
                    let view = make_windows_view(&mut builder, data, len, &mut view_frees);
                    call_args.push(view);
                    call_arg_types.push(MirTy::ptr(MirTy::ptr(MirTy::U8)));
                } else {
                    call_args.push(data);
                    call_arg_types.push(MirTy::I64);
                    call_args.push(len);
                    call_arg_types.push(MirTy::I64);
                }
            }
            AbiTy::StructRef { .. } => {
                call_args.push(value);
                call_arg_types.push(ty.clone());
            }
            other => {
                return Err(BuildError::Message(format!(
                    "E4008: dynamic bridge `{symbol}` does not support parameter type {}",
                    abi::tess_type(other)
                )))
            }
        }
    }

    let out_ty = out_value_ty(&export.ret);
    let out_addr = out_ty.as_ref().map(|ty| {
        let slot = builder.slot(ty.clone(), "out_ret");
        let addr = builder.stack_addr(slot, ty.clone());
        call_args.push(addr);
        call_arg_types.push(MirTy::ptr(ty.clone()));
        addr
    });

    let callee_ty = MirTy::FnPtr(call_arg_types.clone(), Box::new(MirTy::I32));
    let callee = builder.load_fnptr(&cache_symbol, &callee_ty);
    let status = builder.temp();
    builder.emit(MirInstr::CallIndirect {
        dst: Some(status),
        callee,
        args: call_args,
        params: call_arg_types,
        ret: MirTy::I32,
    });
    for view in &view_frees {
        builder.call_unit("tess_free", vec![*view]);
    }

    let zero = builder.const_i32(0);
    let errored = builder.compare(MirTy::I32, CmpPred::Ne, status, zero);
    let error_block = builder.new_block();
    let ok_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: errored,
        then_block: error_block,
        else_block: ok_block,
    });

    builder.switch(error_block);
    let handle = builder.load(MirTy::I64, handle_addr);
    let last_error_ptr = builder.global_ptr(&last_error_label);
    let last_error = builder.call(
        "tess_plugin_symbol",
        vec![handle, last_error_ptr],
        MirTy::I64,
    );
    let status_i64 = builder.cast(status, MirTy::I32, MirTy::I64, CastKind::SExt);
    let reported = builder.call(
        "tess_bridge_from_status_view",
        vec![status_i64, last_error],
        MirTy::I64,
    );
    let returned = builder.cast_if(reported, &MirTy::I64, ret_ty);
    builder.terminate(Terminator::Return(Some(returned)));

    builder.switch(ok_block);
    let zero = builder.const_i64(0);
    let one = builder.const_i64(1);
    let ok = match (&export.ret, out_ty) {
        (AbiTy::Unit, _) => builder.call("tess_abi_result_ok", vec![zero, zero], MirTy::I64),
        (AbiTy::Result(ok_ty, _), _) if matches!(ok_ty.as_ref(), AbiTy::Unit) => {
            builder.call("tess_abi_result_ok", vec![zero, zero], MirTy::I64)
        }
        (ret, Some(out_ty)) => {
            let addr = out_addr.expect("out slot");
            let value = builder.load(out_ty.clone(), addr);
            let payload = match ret {
                AbiTy::Result(ok_ty, _) => match ok_ty.as_ref() {
                    AbiTy::StrOwned => copy_plugin_string(
                        &mut builder,
                        handle_addr,
                        &string_release_label,
                        value,
                        span,
                    ),
                    AbiTy::Array(elem) => copy_plugin_array(
                        &mut builder,
                        handle_addr,
                        &array_release_label,
                        value,
                        elem,
                        span,
                    ),
                    other => payload_to_i64(&mut builder, other, &out_ty, value),
                },
                AbiTy::StrOwned => copy_plugin_string(
                    &mut builder,
                    handle_addr,
                    &string_release_label,
                    value,
                    span,
                ),
                AbiTy::Array(elem) => copy_plugin_array(
                    &mut builder,
                    handle_addr,
                    &array_release_label,
                    value,
                    elem,
                    span,
                ),
                other => payload_to_i64(&mut builder, other, &out_ty, value),
            };
            builder.call("tess_abi_result_ok", vec![payload, one], MirTy::I64)
        }
        _ => {
            return Err(BuildError::Message(format!(
                "E4008: dynamic bridge `{symbol}` cannot wrap return type {}",
                abi::tess_type(&export.ret)
            )))
        }
    };
    let returned = builder.cast_if(ok, &MirTy::I64, ret_ty);
    builder.terminate(Terminator::Return(Some(returned)));
    Ok(builder.function)
}

fn out_value_ty(ret: &AbiTy) -> Option<MirTy> {
    match ret {
        AbiTy::Unit => None,
        AbiTy::Result(ok, _) => match ok.as_ref() {
            AbiTy::Unit => None,
            other => abi_mir_ty(other),
        },
        other => abi_mir_ty(other),
    }
}

fn abi_mir_ty(ty: &AbiTy) -> Option<MirTy> {
    Some(match ty {
        AbiTy::Bool => MirTy::U8,
        AbiTy::Char => MirTy::U32,
        AbiTy::Int(int) => match int {
            IntTy::I8 => MirTy::I8,
            IntTy::I16 => MirTy::I16,
            IntTy::I32 => MirTy::I32,
            IntTy::I64 => MirTy::I64,
            IntTy::U8 => MirTy::U8,
            IntTy::U16 => MirTy::U16,
            IntTy::U32 => MirTy::U32,
            IntTy::U64 => MirTy::U64,
        },
        AbiTy::Float(FloatTy::F32) => MirTy::F32,
        AbiTy::Float(FloatTy::F64) => MirTy::F64,
        AbiTy::StrOwned => MirTy::String,
        AbiTy::Array(elem) => MirTy::ptr(MirTy::Array(Box::new(abi_mir_ty(elem)?))),
        AbiTy::StructRef { name, .. } => MirTy::ptr(MirTy::Struct(name.clone())),
        AbiTy::Unit | AbiTy::Error | AbiTy::StrRef | AbiTy::Slice(_) | AbiTy::Result(_, _) => {
            return None
        }
    })
}

/// Convert a scalar/pointer value into the `Int` payload accepted by
/// `tess_abi_result_ok` (floats are reinterpreted as their bit patterns).
fn payload_to_i64(builder: &mut Builder, abi_ty: &AbiTy, mir_ty: &MirTy, value: VReg) -> VReg {
    match (abi_ty, mir_ty) {
        (AbiTy::Float(FloatTy::F32), MirTy::F32) => {
            let bits = builder.cast(value, MirTy::F32, MirTy::U32, CastKind::Bitcast);
            builder.cast(bits, MirTy::U32, MirTy::I64, CastKind::ZExt)
        }
        (AbiTy::Float(FloatTy::F64), MirTy::F64) => {
            let bits = builder.cast(value, MirTy::F64, MirTy::U64, CastKind::Bitcast);
            builder.cast(bits, MirTy::U64, MirTy::I64, CastKind::Bitcast)
        }
        (AbiTy::Bool, ty) => builder.cast(value, ty.clone(), MirTy::I64, CastKind::ZExt),
        (AbiTy::Char, ty) => builder.cast(value, ty.clone(), MirTy::I64, CastKind::ZExt),
        (AbiTy::Int(int), ty) => match int {
            IntTy::I8 | IntTy::I16 | IntTy::I32 => {
                builder.cast(value, ty.clone(), MirTy::I64, CastKind::SExt)
            }
            IntTy::I64 => value,
            _ => builder.cast(value, ty.clone(), MirTy::I64, CastKind::ZExt),
        },
        _ => value,
    }
}

// ---------------------------------------------------------------------------
// Dynamic view helpers
// ---------------------------------------------------------------------------

fn load_string(builder: &mut Builder, value: VReg, ty: &MirTy) -> Option<VReg> {
    match ty {
        MirTy::String => Some(value),
        MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::String) => {
            Some(builder.load(MirTy::String, value))
        }
        MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::Ptr(inner2) if matches!(inner2.as_ref(), MirTy::String)) =>
        {
            let slot = builder.load(inner.as_ref().clone(), value);
            Some(builder.load(MirTy::String, slot))
        }
        _ => None,
    }
}

fn load_array(builder: &mut Builder, value: VReg, ty: &MirTy) -> Option<VReg> {
    match ty {
        MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::Array(_)) => Some(value),
        MirTy::Array(_) => Some(value),
        MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::Ptr(inner2) if matches!(inner2.as_ref(), MirTy::Array(_))) => {
            Some(builder.load(inner.as_ref().clone(), value))
        }
        _ => None,
    }
}

fn string_fields(builder: &mut Builder, string: VReg) -> (VReg, VReg) {
    let len_slot = builder.slot(MirTy::I64, "str_len");
    let data_slot = builder.slot(MirTy::I64, "str_data");
    let len_addr = builder.stack_addr(len_slot, MirTy::I64);
    let data_addr = builder.stack_addr(data_slot, MirTy::I64);
    builder.call_unit("tess_bridge_str_fields", vec![string, len_addr, data_addr]);
    let len = builder.load(MirTy::I64, len_addr);
    let data = builder.load(MirTy::I64, data_addr);
    (data, len)
}

fn array_fields(builder: &mut Builder, array: VReg) -> (VReg, VReg) {
    let len_slot = builder.slot(MirTy::I64, "arr_len");
    let data_slot = builder.slot(MirTy::I64, "arr_data");
    let len_addr = builder.stack_addr(len_slot, MirTy::I64);
    let data_addr = builder.stack_addr(data_slot, MirTy::I64);
    builder.call_unit("tess_bridge_array_fields", vec![array, len_addr, data_addr]);
    let len = builder.load(MirTy::I64, len_addr);
    let data = builder.load(MirTy::I64, data_addr);
    (data, len)
}

/// Build the Win64 `TessStrView`/`TessSliceView` aggregate for one argument.
///
/// Win64 passes 16-byte aggregates by reference, so the bridge allocates a
/// 16-byte block, stores `{data, len}` at offsets 0 and 8, and passes its
/// address as a single argument (the shape the M22Q cdylib wrappers load).
/// The block is recorded in `frees` and released after the indirect call.
fn make_windows_view(builder: &mut Builder, data: VReg, len: VReg, frees: &mut Vec<VReg>) -> VReg {
    let size = builder.const_i64(16);
    let raw = builder.call("tess_alloc", vec![size], MirTy::I64);
    frees.push(raw);
    let data_ptr = builder.cast(data, MirTy::I64, MirTy::ptr(MirTy::U8), CastKind::Bitcast);
    builder.store(MirTy::ptr(MirTy::U8), raw, data_ptr);
    let len_addr = builder.ptr_offset(raw, 8, MirTy::ptr(MirTy::I64));
    builder.store(MirTy::I64, len_addr, len);
    builder.cast(
        raw,
        MirTy::I64,
        MirTy::ptr(MirTy::ptr(MirTy::U8)),
        CastKind::Bitcast,
    )
}

fn copy_plugin_string(
    builder: &mut Builder,
    handle_addr: VReg,
    release_label: &str,
    value: VReg,
    span: Span,
) -> VReg {
    let (data, len) = string_fields(builder, value);
    let copy = builder.call("tess_str_new", vec![data, len], MirTy::String);
    release_plugin_value(
        builder,
        handle_addr,
        release_label,
        value,
        MirTy::String,
        span,
    );
    copy
}

fn copy_plugin_array(
    builder: &mut Builder,
    handle_addr: VReg,
    release_label: &str,
    value: VReg,
    elem: &AbiTy,
    span: Span,
) -> VReg {
    let (data, len) = array_fields(builder, value);
    let (elem_size, is_string) = abi::slice_elem(elem);
    let size = builder.const_i64(elem_size as i64);
    let strings = builder.const_i64(is_string as i64);
    let array_ty = MirTy::ptr(MirTy::Array(Box::new(
        abi_mir_ty(elem).unwrap_or(MirTy::I64),
    )));
    let copy = builder.call(
        "tess_array_from_view",
        vec![data, len, size, strings],
        array_ty.clone(),
    );
    release_plugin_value(builder, handle_addr, release_label, value, array_ty, span);
    copy
}

fn release_plugin_value(
    builder: &mut Builder,
    handle_addr: VReg,
    release_label: &str,
    value: VReg,
    value_ty: MirTy,
    _span: Span,
) {
    let handle = builder.load(MirTy::I64, handle_addr);
    let release_ptr = builder.global_ptr(release_label);
    let release = builder.call("tess_plugin_symbol", vec![handle, release_ptr], MirTy::I64);
    // Older plugins may omit the ABI release helper; mirror the C bridge's
    // `if (release != 0)` guard instead of calling a null pointer.
    let zero = builder.const_i64(0);
    let missing = builder.compare(MirTy::I64, CmpPred::Eq, release, zero);
    let call_block = builder.new_block();
    let join_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: missing,
        then_block: join_block,
        else_block: call_block,
    });
    builder.switch(call_block);
    let release_ty = MirTy::FnPtr(vec![value_ty.clone()], Box::new(MirTy::Unit));
    let release = builder.cast(release, MirTy::I64, release_ty.clone(), CastKind::Bitcast);
    builder.emit(MirInstr::CallIndirect {
        dst: None,
        callee: release,
        args: vec![value],
        params: vec![value_ty],
        ret: MirTy::Unit,
    });
    builder.terminate(Terminator::Goto(join_block));
    builder.switch(join_block);
}

// ---------------------------------------------------------------------------
// Call-site signature discovery
// ---------------------------------------------------------------------------

fn collect_calls(module: &MirProgram) -> BTreeMap<String, (Vec<MirTy>, MirTy)> {
    let mut out: BTreeMap<String, (Vec<MirTy>, MirTy)> = BTreeMap::new();
    for function in &module.functions {
        let mut types: HashMap<VReg, MirTy> = function
            .params
            .iter()
            .map(|param| (param.reg, param.ty.clone()))
            .collect();
        for block in &function.blocks {
            for instr in &block.instrs {
                if let Some((reg, ty)) = instr.dst() {
                    types.insert(reg, ty);
                }
                if let MirInstr::Call {
                    symbol, args, ret, ..
                } = instr
                {
                    if out.contains_key(symbol) {
                        continue;
                    }
                    let arg_types = args
                        .iter()
                        .map(|arg| types.get(arg).cloned().unwrap_or(MirTy::I64))
                        .collect();
                    out.insert(symbol.clone(), (arg_types, ret.clone()));
                }
            }
        }
    }
    out
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// MIR builder
// ---------------------------------------------------------------------------

struct Builder {
    function: MirFunction,
    next_reg: VReg,
    next_slot: SlotId,
    current: usize,
}

impl Builder {
    fn new(
        symbol: &str,
        params: Vec<(String, MirTy)>,
        ret: MirTy,
        span: Span,
        export: bool,
    ) -> Self {
        let mut reg = 0u32;
        let params = params
            .into_iter()
            .map(|(name, ty)| {
                let param = MirParam { reg, ty, name };
                reg += 1;
                param
            })
            .collect();
        Self {
            function: MirFunction {
                symbol: symbol.to_string(),
                params,
                ret,
                blocks: vec![MirBlock {
                    label: 0,
                    instrs: Vec::new(),
                    terminator: Terminator::Unreachable,
                }],
                locals: Vec::new(),
                span,
                export,
            },
            next_reg: reg,
            next_slot: 0,
            current: 0,
        }
    }

    fn temp(&mut self) -> VReg {
        let reg = self.next_reg;
        self.next_reg += 1;
        reg
    }

    fn emit(&mut self, instr: MirInstr) {
        self.function.blocks[self.current].instrs.push(instr);
    }

    fn terminate(&mut self, terminator: Terminator) {
        self.function.blocks[self.current].terminator = terminator;
    }

    fn new_block(&mut self) -> BlockId {
        let label = self.function.blocks.len() as BlockId;
        self.function.blocks.push(MirBlock {
            label,
            instrs: Vec::new(),
            terminator: Terminator::Unreachable,
        });
        label
    }

    fn switch(&mut self, block: BlockId) {
        self.current = block as usize;
    }

    fn slot(&mut self, ty: MirTy, name: &str) -> SlotId {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.function.locals.push(MirLocal {
            slot,
            ty,
            name: name.to_string(),
            debug: false,
            scope: None,
        });
        slot
    }

    fn ptr_offset(&mut self, base: VReg, offset: i64, ty: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::PtrOffset {
            dst,
            ty,
            base,
            offset,
        });
        dst
    }

    fn stack_addr(&mut self, slot: SlotId, pointee: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::StackAddr {
            dst,
            ty: MirTy::ptr(pointee),
            slot,
        });
        dst
    }

    fn global_ptr(&mut self, symbol: &str) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::GlobalAddr {
            dst,
            ty: MirTy::ptr(MirTy::U8),
            symbol: symbol.to_string(),
        });
        dst
    }

    fn global_i64(&mut self, symbol: &str) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::GlobalAddr {
            dst,
            ty: MirTy::ptr(MirTy::I64),
            symbol: symbol.to_string(),
        });
        dst
    }

    fn load(&mut self, ty: MirTy, ptr: VReg) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Load {
            dst,
            ty: ty.clone(),
            ptr,
        });
        dst
    }

    fn load_fnptr(&mut self, symbol: &str, ty: &MirTy) -> VReg {
        // The cache symbol is declared as `.quad 0`; a second typed address
        // keeps the verifier's `ptr<ty>` rule satisfied.
        let ptr = self.temp();
        self.emit(MirInstr::GlobalAddr {
            dst: ptr,
            ty: MirTy::ptr(ty.clone()),
            symbol: symbol.to_string(),
        });
        self.load(ty.clone(), ptr)
    }

    fn store(&mut self, ty: MirTy, ptr: VReg, value: VReg) {
        self.emit(MirInstr::Store { ty, ptr, value });
    }

    fn const_i64(&mut self, value: i64) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::I64,
            value: Const::Int(value),
        });
        dst
    }

    fn const_i32(&mut self, value: i32) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::I32,
            value: Const::Int(value as i64),
        });
        dst
    }

    fn compare(&mut self, ty: MirTy, pred: CmpPred, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Compare {
            dst,
            ty,
            pred,
            lhs,
            rhs,
        });
        dst
    }

    fn cast(&mut self, value: VReg, from: MirTy, to: MirTy, kind: CastKind) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Cast {
            dst,
            from,
            to,
            kind,
            value,
        });
        dst
    }

    /// Bitcast only when the types differ (the verifier rejects no-op casts).
    fn cast_if(&mut self, value: VReg, from: &MirTy, to: &MirTy) -> VReg {
        if from == to {
            value
        } else {
            self.cast(value, from.clone(), to.clone(), CastKind::Bitcast)
        }
    }

    fn call(&mut self, symbol: &str, args: Vec<VReg>, ret: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Call {
            dst: Some(dst),
            symbol: symbol.to_string(),
            args,
            ret,
        });
        dst
    }

    fn call_unit(&mut self, symbol: &str, args: Vec<VReg>) {
        self.emit(MirInstr::Call {
            dst: None,
            symbol: symbol.to_string(),
            args,
            ret: MirTy::Unit,
        });
    }
}

// ---------------------------------------------------------------------------
// Hand-written assembly helpers
// ---------------------------------------------------------------------------

/// Copy `TessStr`/`TessArray` fields into caller out-pointers and convert a
/// plugin `TessStatus` plus `tess_abi_last_error` into the error `Result`.
///
/// `tess_bridge_str_fields(str, len_out, data_out)`,
/// `tess_bridge_array_fields(array, len_out, data_out)`, and
/// `tess_bridge_from_status_view(status, last_error_fn)`.
const BRIDGE_HELPERS: &str = r#"
	.text
	.type tess_bridge_str_fields, @function
tess_bridge_str_fields:
	testq %rdi, %rdi
	je .Ltess_bridge_str_empty
	movq 8(%rdi), %rax
	movq %rax, (%rsi)
	movq 16(%rdi), %rax
	movq %rax, (%rdx)
	ret
.Ltess_bridge_str_empty:
	xorl %eax, %eax
	movq %rax, (%rsi)
	movq %rax, (%rdx)
	ret

	.type tess_bridge_array_fields, @function
tess_bridge_array_fields:
	testq %rdi, %rdi
	je .Ltess_bridge_array_empty
	movq (%rdi), %rax
	movq %rax, (%rsi)
	movq 8(%rdi), %rax
	movq %rax, (%rdx)
	ret
.Ltess_bridge_array_empty:
	xorl %eax, %eax
	movq %rax, (%rsi)
	movq %rax, (%rdx)
	ret

	.type tess_bridge_from_status_view, @function
tess_bridge_from_status_view:
	pushq %rbx
	movq %rdi, %rbx
	testq %rsi, %rsi
	je .Ltess_bridge_no_last_error
	call *%rsi
	movq %rax, %rsi
	jmp .Ltess_bridge_report_status
.Ltess_bridge_no_last_error:
	xorl %esi, %esi
	xorl %edx, %edx
.Ltess_bridge_report_status:
	movl %ebx, %edi
	call tess_abi_result_from_status
	popq %rbx
	ret
"#;

/// Win64 variants of [`BRIDGE_HELPERS`]. Arguments arrive in rcx/rdx/r8 and
/// every call site reserves 32 bytes of shadow space with 16-byte alignment.
/// `tess_bridge_from_status_view` calls the plugin's `tess_abi_last_error`
/// through the Win64 hidden sret pointer (rcx) and then forwards the view to
/// `tess_abi_result_from_status`.
const BRIDGE_HELPERS_WINDOWS: &str = r#"
	.text
tess_bridge_str_fields:
	testq %rcx, %rcx
	je .Ltess_bridge_str_empty
	movq 8(%rcx), %rax
	movq %rax, (%rdx)
	movq 16(%rcx), %rax
	movq %rax, (%r8)
	ret
.Ltess_bridge_str_empty:
	xorl %eax, %eax
	movq %rax, (%rdx)
	movq %rax, (%r8)
	ret

tess_bridge_array_fields:
	testq %rcx, %rcx
	je .Ltess_bridge_array_empty
	movq (%rcx), %rax
	movq %rax, (%rdx)
	movq 8(%rcx), %rax
	movq %rax, (%r8)
	ret
.Ltess_bridge_array_empty:
	xorl %eax, %eax
	movq %rax, (%rdx)
	movq %rax, (%r8)
	ret

tess_bridge_from_status_view:
	pushq %rbx
	subq $48, %rsp
	movl %ecx, %ebx
	testq %rdx, %rdx
	je .Ltess_bridge_no_last_error
	leaq 32(%rsp), %rcx
	call *%rdx
	movq 32(%rsp), %rdx
	movq 40(%rsp), %r8
	jmp .Ltess_bridge_report_status
.Ltess_bridge_no_last_error:
	xorl %edx, %edx
	xorl %r8d, %r8d
.Ltess_bridge_report_status:
	movl %ebx, %ecx
	call tess_abi_result_from_status
	addq $48, %rsp
	popq %rbx
	ret
"#;
