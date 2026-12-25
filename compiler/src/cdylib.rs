//! M22G: Linux cdylib code generation.
//!
//! Builds a shared object from a `tess.toml` export contract without invoking
//! clang, LLVM or the system assembler:
//!
//! ```text
//! typed AST -> MIR (internal functions) + MIR C ABI wrappers
//!           -> self-hosted assembler -> ELF64 object
//!           -> tess-link --shared + libtessrt.a -> .so
//! ```
//!
//! Each export becomes a `TessStatus` wrapper that mirrors the v0.3 generated C
//! wrapper semantics: a libc `setjmp` panic boundary on the runtime guard
//! buffer, argument validation, copy/coercion of borrowed strings and slices,
//! `Result` unpacking, and temporary release. `tess_abi_version` is a small
//! MIR function; `tess_abi_info` returns the 16-byte view in `rax:rdx`, which
//! MIR cannot express (aggregate returns use a hidden sret), so it is emitted
//! as a hand-written assembly block.
//!
//! M22Q extends the same pipeline to Windows x86-64: the wrappers follow the
//! Win64 C ABI (16-byte views are passed by reference, so the wrapper takes a
//! single view pointer and loads `{data,len}`), and the panic boundary uses
//! the CRT-free `setjmp`/`longjmp` from `runtime/platform/windows/ffi_guard.s`.
//! The object is COFF and `tess-link --shared` emits a PE32+ DLL.
//!
//! Debug info and the plugin bridge remain on the M22 migration list and fail
//! explicitly.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::abi::{self, AbiArtifacts, AbiTy};
use crate::ast::Program;
use crate::backend;
use crate::check::TypeTable;
use crate::codegen::{BuildError, CodegenOptions};
use crate::mir::{
    MirProgram,
    BlockId, CastKind, CmpPred, Const, MirBlock, MirFunction, MirInstr, MirLocal, MirParam, MirTy,
    SlotId, Terminator, VReg,
};
use crate::obj::ObjectFormat;
use crate::span::Span;
use crate::ty::{FloatTy, IntTy};

/// Runtime ABI helpers exported by every Tess cdylib (M22G).
const CDYLIB_EXPORTS: &[&str] = &[
    "tess_abi_array_release",
    "tess_abi_array_view",
    "tess_abi_info",
    "tess_abi_last_error",
    "tess_abi_string_release",
    "tess_abi_string_view",
    "tess_abi_version",
];

const MSG_BOOL: &str = "Bool parameter must be 0 or 1";
const MSG_CHAR: &str = "Char parameter is not a Unicode scalar";
const MSG_STR: &str = "string view length must be non-negative";
const MSG_SLICE: &str = "slice length must be non-negative";

fn validate_shared_request(options: &CodegenOptions, target: &str) -> Result<bool, BuildError> {
    if options.debug {
        return Err(BuildError::Message(
            "E4020: debug information is not supported for shared objects by the self-hosted linker yet (M22 follow-up work)".to_string(),
        ));
    }
    if !options.link_args.is_empty() {
        return Err(BuildError::Message(
            "E4020: `--link-arg` is not supported by the self-hosted cdylib path (M22 follow-up work)"
                .to_string(),
        ));
    }
    let windows_target = target == "x86_64-pc-windows-msvc";
    if !windows_target && target != "x86_64-unknown-linux-gnu" {
        return Err(BuildError::Message(format!(
            "E4020: cdylib code generation supports x86_64 Linux and Windows only; target `{target}` is on the M22 migration list"
        )));
    }
    Ok(windows_target)
}

/// Lower a plugin program to a cdylib MIR module (internal functions plus C
/// ABI wrappers and `tess_abi_version`). v0.6.6: shared with the `.mb`/`.tlb`
/// plugin pipeline so the compiled MIR can be packaged and rebuilt later.
pub(crate) fn lower_cdylib_mir(
    program: &Program,
    table: &TypeTable,
    artifacts: &AbiArtifacts,
    target: &str,
) -> Result<MirProgram, BuildError> {
    lower_cdylib_mir_with_plugins(program, table, artifacts, target, &HashMap::new(), None)
        .map(|(module, _)| module)
}

/// v0.6.11: lower a plugin library that may call dependent plugins
/// (`export = "static"` / `"dynamic"`). Returns the MIR plus extra bridge
/// assembly (dynamic helper shims and `.rodata` strings) that must be kept
/// alongside the `.mb` (stored as `bridge.s` in the `.tlb`).
pub(crate) fn lower_cdylib_mir_with_plugins(
    program: &Program,
    table: &TypeTable,
    artifacts: &AbiArtifacts,
    target: &str,
    extern_symbols: &HashMap<String, String>,
    plugin: Option<&crate::bridge::PluginBuild>,
) -> Result<(MirProgram, String), BuildError> {
    let windows_target = target == "x86_64-pc-windows-msvc";
    let mut module = if plugin.is_some() {
        let externs: std::collections::HashSet<String> =
            extern_symbols.keys().cloned().collect();
        crate::lower::lower_program_with_externs(
            program,
            table,
            target,
            &externs,
            extern_symbols,
        )
        .map_err(BuildError::Diagnostics)?
    } else {
        crate::lower::lower_program(program, table, target).map_err(BuildError::Diagnostics)?
    };
    for function in &mut module.functions {
        function.export = false;
    }
    for global in &mut module.globals {
        global.export = false;
    }

    let mut used_messages: BTreeSet<&'static str> = BTreeSet::new();
    let mut wrappers: Vec<MirFunction> = Vec::new();
    for export in &artifacts.exports {
        let internal_symbol = format!("tess_fn_{}", export.tess_name);
        let (internal_params, internal_ret) = module
            .functions
            .iter()
            .find(|function| function.symbol == internal_symbol)
            .map(|function| {
                (
                    function
                        .params
                        .iter()
                        .map(|param| param.ty.clone())
                        .collect::<Vec<_>>(),
                    function.ret.clone(),
                )
            })
            .ok_or_else(|| {
                BuildError::Message(format!(
                    "E4008: exported function `{}` was not lowered to MIR (`{internal_symbol}`)",
                    export.tess_name
                ))
            })?;
        if module
            .functions
            .iter()
            .any(|function| function.symbol == export.symbol)
            || export.symbol == "tess_abi_version"
            || export.symbol == "tess_abi_info"
        {
            return Err(BuildError::Message(format!(
                "E4008: export symbol `{}` collides with an internal symbol",
                export.symbol
            )));
        }
        wrappers.push(build_wrapper(
            export,
            &internal_params,
            &internal_ret,
            program.span,
            windows_target,
            &mut used_messages,
        )?);
    }

    let version = artifacts.abi_version as i32;
    module
        .functions
        .push(abi_version_function(version, program.span));
    let mut symbols: BTreeSet<String> = module
        .functions
        .iter()
        .map(|function| function.symbol.clone())
        .collect();
    for wrapper in wrappers {
        if !symbols.insert(wrapper.symbol.clone()) {
            return Err(BuildError::Message(format!(
                "E4008: duplicate wrapper symbol `{}`",
                wrapper.symbol
            )));
        }
        module.functions.push(wrapper);
    }

    let mut extra_asm = String::new();
    if let Some(plugin) = plugin {
        extra_asm = crate::bridge::append(&mut module, plugin, program.span, windows_target)?;
    }

    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "internal MIR verification failed for cdylib ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(8) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(BuildError::Message(message));
    }
    Ok((module, extra_asm))
}

/// Build a shared object from `artifacts.exports` (M22G/M22Q).
pub(crate) fn build(
    program: &Program,
    table: &TypeTable,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
    artifacts: &AbiArtifacts,
) -> Result<PathBuf, BuildError> {
    let target = crate::plugin::target_triple();
    validate_shared_request(options, target)?;
    let module = lower_cdylib_mir(program, table, artifacts, target)?;
    build_shared_from_mir(
        &module,
        &artifacts.manifest_json,
        output,
        emit_asm,
        options,
        target,
    )
}

/// Recompute which invalid-argument message labels the emitted assembly uses.
/// The labels are fixed; this keeps the `.mb` round-trip identical to the
/// direct pipeline without storing extra metadata.
fn messages_used_by_assembly(assembly: &str) -> BTreeSet<&'static str> {
    let mut messages: BTreeSet<&'static str> = BTreeSet::new();
    for message in [MSG_BOOL, MSG_CHAR, MSG_STR, MSG_SLICE] {
        if assembly.contains(message_label(message)) {
            messages.insert(message);
        }
    }
    messages
}

/// Emit assembly, assemble and link a shared library from a cdylib MIR module
/// (v0.6.6). Used both by the direct plugin build and when rebuilding from a
/// `.tlb` archive's `plugin.mb`.
pub(crate) fn build_shared_from_mir(
    module: &MirProgram,
    manifest_json: &str,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
    target: &str,
) -> Result<PathBuf, BuildError> {
    build_shared_from_mir_with_asm(module, manifest_json, output, emit_asm, options, target, "")
}

/// v0.6.11: like [`build_shared_from_mir`], appending extra bridge assembly
/// stored in the `.tlb` (`bridge.s`) for dynamic dependency bridges.
pub(crate) fn build_shared_from_mir_with_asm(
    module: &MirProgram,
    manifest_json: &str,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
    target: &str,
    extra_asm: &str,
) -> Result<PathBuf, BuildError> {
    let windows_target = validate_shared_request(options, target)?;
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "internal MIR verification failed for cdylib ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(8) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(BuildError::Message(message));
    }

    let mut assembly = backend::x86_64::emit_module(module, options.json_errors)
        .map_err(|message| BuildError::Message(format!("E4008: {message}")))?;
    if !extra_asm.is_empty() {
        assembly.push('\n');
        assembly.push_str(extra_asm);
        if !extra_asm.ends_with('\n') {
            assembly.push('\n');
        }
    }
    let messages = messages_used_by_assembly(&assembly);
    append_abi_info(&mut assembly, manifest_json, &messages, windows_target);

    if emit_asm {
        let path = output.with_extension("s");
        fs::write(&path, &assembly).map_err(|err| {
            BuildError::Message(format!("cannot write {}: {err}", path.display()))
        })?;
    }

    let (object, _debug) = crate::asm::assemble_with_debug(&assembly, ObjectFormat::host())
        .map_err(|message| BuildError::Message(format!("tess-asm: error: {message}")))?;
    let bytes = object
        .write()
        .map_err(|message| BuildError::Message(format!("tess-obj: error: {message}")))?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir().join(format!("tess-cdylib-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        BuildError::Message(format!("cannot create {}: {err}", temp_dir.display()))
    })?;
    let object_path = temp_dir.join(format!("library.{}", ObjectFormat::host().extension()));
    fs::write(&object_path, bytes).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", object_path.display()))
    })?;

    let archive = match &options.runtime_archive {
        Some(archive) => archive.clone(),
        None => crate::cli::host_runtime_archive().map_err(BuildError::Message)?,
    };

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };
    if let Some(parent) = output_abs.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            BuildError::Message(format!("cannot create {}: {err}", parent.display()))
        })?;
    }

    let link_options = crate::link::LinkOptions {
        inputs: vec![object_path, archive],
        output: output_abs.clone(),
        target: target.to_string(),
        entry: None,
        print_map: false,
        shared: true,
        exports: CDYLIB_EXPORTS.iter().map(|name| name.to_string()).collect(),
        // v0.6.9: forward the `extern [ "library" ] fn` declarations so
        // shared-library builds can import declared platform/third-party
        // symbols (`kernel32.dll`/`libc.so.6` or a named DLL/SO).
        allow_imports: options
            .extern_imports
            .iter()
            .map(|import| match &import.library {
                Some(library) => {
                    crate::link::ImportAllow::from_library(&import.symbol, library)
                }
                None => crate::link::ImportAllow::system(&import.symbol),
            })
            .collect(),
    };
    let result = crate::link::link(&link_options)
        .map_err(|message| BuildError::Message(format!("tess-link: error: {message}")));
    let _ = fs::remove_dir_all(&temp_dir);
    result?;
    Ok(output_abs)
}

// ---------------------------------------------------------------------------
// Wrapper MIR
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

    fn stack_addr(&mut self, slot: SlotId, pointee: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::StackAddr {
            dst,
            ty: MirTy::ptr(pointee),
            slot,
        });
        dst
    }

    fn global_addr(&mut self, symbol: &str) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::GlobalAddr {
            dst,
            ty: MirTy::ptr(MirTy::U8),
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

    fn store(&mut self, ty: MirTy, ptr: VReg, value: VReg) {
        self.emit(MirInstr::Store { ty, ptr, value });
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

    fn const_u8(&mut self, value: u8) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::U8,
            value: Const::UInt(u64::from(value)),
        });
        dst
    }

    fn const_u32(&mut self, value: u32) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::U32,
            value: Const::UInt(u64::from(value)),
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

enum Plan {
    Scalar {
        reg: VReg,
        abi: AbiTy,
        mir: MirTy,
    },
    Str {
        data: VReg,
        len: VReg,
    },
    Slice {
        data: VReg,
        len: VReg,
        elem: AbiTy,
        elem_mir: MirTy,
    },
    StructRef {
        reg: VReg,
        name: String,
    },
    /// Win64: `TessStrView` arrives by reference; resolved into `Str` after the
    /// builder exists.
    StrView {
        view: VReg,
    },
    /// Win64: `TessSliceView` arrives by reference; resolved into `Slice`.
    SliceView {
        view: VReg,
        elem: AbiTy,
        elem_mir: MirTy,
    },
}

fn message_label(message: &str) -> &'static str {
    match message {
        MSG_BOOL => ".Ltess_cdylib_msg_bool",
        MSG_CHAR => ".Ltess_cdylib_msg_char",
        MSG_STR => ".Ltess_cdylib_msg_str",
        _ => ".Ltess_cdylib_msg_slice",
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

fn scalar_mir_ty(ty: &AbiTy) -> Option<MirTy> {
    match ty {
        AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => abi_mir_ty(ty),
        _ => None,
    }
}

fn build_wrapper(
    export: &abi::ExportInfo,
    internal_params: &[MirTy],
    internal_ret: &MirTy,
    span: Span,
    windows_views: bool,
    used_messages: &mut BTreeSet<&'static str>,
) -> Result<MirFunction, BuildError> {
    let mut params: Vec<(String, MirTy)> = Vec::new();
    let mut plans: Vec<Plan> = Vec::new();
    for param in &export.params {
        let index = params.len() as VReg;
        match &param.ty {
            AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => {
                let mir = scalar_mir_ty(&param.ty).expect("scalar type");
                params.push((param.name.clone(), mir.clone()));
                plans.push(Plan::Scalar {
                    reg: index,
                    abi: param.ty.clone(),
                    mir,
                });
            }
            AbiTy::StrRef => {
                if windows_views {
                    // Win64 passes the 16-byte view by reference.
                    params.push((
                        format!("{}_view", param.name),
                        MirTy::ptr(MirTy::ptr(MirTy::U8)),
                    ));
                    plans.push(Plan::StrView { view: index });
                } else {
                    params.push((format!("{}_ptr", param.name), MirTy::ptr(MirTy::U8)));
                    params.push((format!("{}_len", param.name), MirTy::I64));
                    plans.push(Plan::Str {
                        data: index,
                        len: index + 1,
                    });
                }
            }
            AbiTy::Slice(elem) => {
                let elem_mir = scalar_mir_ty(elem).ok_or_else(|| {
                    BuildError::Message(
                        "E4008: slice elements must be scalars for cdylib generation".to_string(),
                    )
                })?;
                if windows_views {
                    params.push((
                        format!("{}_view", param.name),
                        MirTy::ptr(MirTy::ptr(MirTy::U8)),
                    ));
                    plans.push(Plan::SliceView {
                        view: index,
                        elem: (**elem).clone(),
                        elem_mir,
                    });
                } else {
                    params.push((format!("{}_ptr", param.name), MirTy::ptr(MirTy::U8)));
                    params.push((format!("{}_len", param.name), MirTy::I64));
                    plans.push(Plan::Slice {
                        data: index,
                        len: index + 1,
                        elem: (**elem).clone(),
                        elem_mir,
                    });
                }
            }
            AbiTy::StructRef { name, .. } => {
                params.push((param.name.clone(), MirTy::ptr(MirTy::Struct(name.clone()))));
                plans.push(Plan::StructRef {
                    reg: index,
                    name: name.clone(),
                });
            }
            other => {
                return Err(BuildError::Message(format!(
                    "E4008: cdylib parameter `{}` type {} is not supported",
                    param.name,
                    abi::tess_type(other)
                )))
            }
        }
    }

    let out_value = match &export.ret {
        AbiTy::Unit => None,
        AbiTy::Result(ok, _) => match ok.as_ref() {
            AbiTy::Unit => None,
            other => Some(abi_mir_ty(other).ok_or_else(|| {
                BuildError::Message("E4008: `Result` payload is not cdylib-compatible".to_string())
            })?),
        },
        other => Some(abi_mir_ty(other).ok_or_else(|| {
            BuildError::Message(format!(
                "E4008: return type {} is not cdylib-compatible",
                abi::tess_type(other)
            ))
        })?),
    };
    let out_reg = out_value.as_ref().map(|ty| {
        let reg = params.len() as VReg;
        params.push(("out_ret".to_string(), MirTy::ptr(ty.clone())));
        reg
    });

    let mut builder = Builder::new(&export.symbol, params, MirTy::I32, span, true);

    // Win64 view parameters arrive as pointers to the 16-byte view; load
    // `{data, len}` here and continue on the shared Str/Slice path.
    for plan in plans.iter_mut() {
        match plan {
            Plan::StrView { view } => {
                let view = *view;
                let data = builder.load(MirTy::ptr(MirTy::U8), view);
                let len_addr = builder.ptr_offset(view, 8, MirTy::ptr(MirTy::I64));
                let len = builder.load(MirTy::I64, len_addr);
                *plan = Plan::Str { data, len };
            }
            Plan::SliceView {
                view,
                elem,
                elem_mir,
            } => {
                let view = *view;
                let elem = elem.clone();
                let elem_mir = elem_mir.clone();
                let data = builder.load(MirTy::ptr(MirTy::U8), view);
                let len_addr = builder.ptr_offset(view, 8, MirTy::ptr(MirTy::I64));
                let len = builder.load(MirTy::I64, len_addr);
                *plan = Plan::Slice {
                    data,
                    len,
                    elem,
                    elem_mir,
                };
            }
            _ => {}
        }
    }

    // Panic boundary: `setjmp(*tess_ffi_jmp_buffer())`.
    let buffer = builder.call("tess_ffi_jmp_buffer", Vec::new(), MirTy::ptr(MirTy::U8));
    let jump = builder.call("setjmp", vec![buffer], MirTy::I32);
    let zero = builder.const_i32(0);
    let panicking = builder.compare(MirTy::I32, CmpPred::Ne, jump, zero);
    let panic_block = builder.new_block();
    let checks_block = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond: panicking,
        then_block: panic_block,
        else_block: checks_block,
    });
    builder.switch(panic_block);
    let one = builder.const_i32(1);
    builder.terminate(Terminator::Return(Some(one)));
    builder.switch(checks_block);

    for plan in &plans {
        match plan {
            Plan::Scalar { reg, abi, .. } => match abi {
                AbiTy::Bool => {
                    let limit = builder.const_u8(1);
                    let over = builder.compare(MirTy::U8, CmpPred::Gt, *reg, limit);
                    guard_check(&mut builder, over, MSG_BOOL, used_messages);
                }
                AbiTy::Char => {
                    let limit = builder.const_u32(0x10FFFF);
                    let over = builder.compare(MirTy::U32, CmpPred::Gt, *reg, limit);
                    guard_check(&mut builder, over, MSG_CHAR, used_messages);
                }
                _ => {}
            },
            Plan::Str { len, .. } | Plan::Slice { len, .. } => {
                let zero = builder.const_i64(0);
                let negative = builder.compare(MirTy::I64, CmpPred::Lt, *len, zero);
                let message = match plan {
                    Plan::Str { .. } => MSG_STR,
                    _ => MSG_SLICE,
                };
                guard_check(&mut builder, negative, message, used_messages);
            }
            Plan::StructRef { .. } => {}
            Plan::StrView { .. } | Plan::SliceView { .. } => {
                unreachable!("view plans are resolved before validation")
            }
        }
    }

    builder.call_unit("tess_ffi_guard_arm", Vec::new());

    let mut call_args: Vec<VReg> = Vec::new();
    let mut releases: Vec<(bool, VReg)> = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let expected = internal_params.get(index).cloned();
        let produced = match plan {
            Plan::Scalar { reg, abi, mir } => match abi {
                AbiTy::Bool => (
                    builder.cast(*reg, MirTy::U8, MirTy::Bool, CastKind::Bitcast),
                    MirTy::Bool,
                ),
                AbiTy::Char => (
                    builder.cast(*reg, MirTy::U32, MirTy::Char, CastKind::Bitcast),
                    MirTy::Char,
                ),
                _ => (*reg, mir.clone()),
            },
            Plan::Str { data, len } => {
                let copy = builder.call("tess_str_new", vec![*data, *len], MirTy::String);
                let slot = builder.slot(MirTy::String, &format!("arg{index}"));
                let addr = builder.stack_addr(slot, MirTy::String);
                builder.store(MirTy::String, addr, copy);
                releases.push((true, copy));
                (addr, MirTy::ptr(MirTy::String))
            }
            Plan::Slice {
                data,
                len,
                elem,
                elem_mir,
            } => {
                let (elem_size, is_string) = abi::slice_elem(elem);
                let size = builder.const_i64(elem_size as i64);
                let strings = builder.const_i32(is_string);
                let array_ty = MirTy::ptr(MirTy::Array(Box::new(elem_mir.clone())));
                let copy = builder.call(
                    "tess_array_from_view",
                    vec![*data, *len, size, strings],
                    array_ty.clone(),
                );
                let slot = builder.slot(array_ty.clone(), &format!("arg{index}"));
                let addr = builder.stack_addr(slot, array_ty);
                builder.store(
                    MirTy::ptr(MirTy::Array(Box::new(elem_mir.clone()))),
                    addr,
                    copy,
                );
                releases.push((false, copy));
                (
                    addr,
                    MirTy::ptr(MirTy::ptr(MirTy::Array(Box::new(elem_mir.clone())))),
                )
            }
            Plan::StructRef { reg, name } => {
                let pointer_ty = MirTy::ptr(MirTy::Struct(name.clone()));
                let slot = builder.slot(pointer_ty.clone(), &format!("arg{index}"));
                let addr = builder.stack_addr(slot, pointer_ty);
                builder.store(MirTy::ptr(MirTy::Struct(name.clone())), addr, *reg);
                (addr, MirTy::ptr(MirTy::ptr(MirTy::Struct(name.clone()))))
            }
            Plan::StrView { .. } | Plan::SliceView { .. } => {
                unreachable!("view plans are resolved before argument marshalling")
            }
        };
        if let Some(expected) = expected {
            if expected != produced.1 {
                return Err(BuildError::Message(format!(
                    "E4008: cdylib wrapper for `{}` argument {index} has type {}, but the internal function expects {expected}",
                    export.symbol, produced.1
                )));
            }
        }
        call_args.push(produced.0);
    }

    let internal_symbol = format!("tess_fn_{}", export.tess_name);
    let call_result = if *internal_ret == MirTy::Unit {
        builder.call_unit(&internal_symbol, call_args);
        None
    } else {
        Some(builder.call(&internal_symbol, call_args, internal_ret.clone()))
    };

    match &export.ret {
        AbiTy::Unit => {
            finish_success(&mut builder, &releases);
        }
        AbiTy::Result(_, _) => {
            let raw = call_result.expect("Result returns a value");
            let tag_addr = builder.ptr_offset(raw, 0, MirTy::ptr(MirTy::I64));
            let tag = builder.load(MirTy::I64, tag_addr);
            let zero = builder.const_i64(0);
            let is_err = builder.compare(MirTy::I64, CmpPred::Ne, tag, zero);
            let err_block = builder.new_block();
            let ok_block = builder.new_block();
            builder.terminate(Terminator::CondBr {
                cond: is_err,
                then_block: err_block,
                else_block: ok_block,
            });

            builder.switch(ok_block);
            if let Some(out) = out_reg {
                if let Some(value_ty) = out_value.clone() {
                    let payload_addr = builder.ptr_offset(raw, 8, MirTy::ptr(value_ty.clone()));
                    let value = builder.load(value_ty.clone(), payload_addr);
                    builder.store(value_ty, out, value);
                }
            }
            finish_success(&mut builder, &releases);

            builder.switch(err_block);
            let error_addr = builder.ptr_offset(raw, 8, MirTy::ptr(MirTy::ptr(MirTy::U8)));
            let error = builder.load(MirTy::ptr(MirTy::U8), error_addr);
            let zero = builder.const_i64(0);
            let error_int =
                builder.cast(error, MirTy::ptr(MirTy::U8), MirTy::I64, CastKind::Bitcast);
            let has_error = builder.compare(MirTy::I64, CmpPred::Ne, error_int, zero);
            let set_block = builder.new_block();
            let after_block = builder.new_block();
            builder.terminate(Terminator::CondBr {
                cond: has_error,
                then_block: set_block,
                else_block: after_block,
            });
            builder.switch(set_block);
            let code_addr = builder.ptr_offset(error, 0, MirTy::ptr(MirTy::I64));
            let code = builder.load(MirTy::I64, code_addr);
            let message_addr = builder.ptr_offset(error, 8, MirTy::ptr(MirTy::String));
            let message = builder.load(MirTy::String, message_addr);
            builder.call_unit("tess_ffi_set_error_from_handle", vec![code, message]);
            builder.terminate(Terminator::Goto(after_block));

            builder.switch(after_block);
            builder.call_unit("tess_ffi_guard_disarm", Vec::new());
            emit_releases(&mut builder, &releases);
            let three = builder.const_i32(3);
            builder.terminate(Terminator::Return(Some(three)));
        }
        other => {
            if let (Some(out), Some(out_ty)) = (out_reg, out_value.clone()) {
                let result = call_result.expect("value return");
                let value = match other {
                    AbiTy::Bool => builder.cast(result, MirTy::Bool, MirTy::U8, CastKind::Bitcast),
                    AbiTy::Char => builder.cast(result, MirTy::Char, MirTy::U32, CastKind::Bitcast),
                    _ => result,
                };
                builder.store(out_ty, out, value);
            }
            finish_success(&mut builder, &releases);
        }
    }

    Ok(builder.function)
}

/// Emit one validation branch: `cond` true jumps to a block that records
/// `message` through `tess_ffi_set_invalid` and returns status 2.
fn guard_check(
    builder: &mut Builder,
    cond: VReg,
    message: &'static str,
    used_messages: &mut BTreeSet<&'static str>,
) {
    used_messages.insert(message);
    let invalid = builder.new_block();
    let next = builder.new_block();
    builder.terminate(Terminator::CondBr {
        cond,
        then_block: invalid,
        else_block: next,
    });
    builder.switch(invalid);
    let label = message_label(message);
    let address = builder.global_addr(label);
    builder.call_unit("tess_ffi_set_invalid", vec![address]);
    let two = builder.const_i32(2);
    builder.terminate(Terminator::Return(Some(two)));
    builder.switch(next);
}

fn finish_success(builder: &mut Builder, releases: &[(bool, VReg)]) {
    builder.call_unit("tess_ffi_guard_disarm", Vec::new());
    emit_releases(builder, releases);
    let zero = builder.const_i32(0);
    builder.terminate(Terminator::Return(Some(zero)));
}

fn emit_releases(builder: &mut Builder, releases: &[(bool, VReg)]) {
    for (is_string, value) in releases {
        if *is_string {
            builder.call_unit("tess_str_release", vec![*value]);
        } else {
            builder.call_unit("tess_array_release", vec![*value]);
        }
    }
}

fn abi_version_function(version: i32, span: Span) -> MirFunction {
    let mut builder = Builder::new("tess_abi_version", Vec::new(), MirTy::I32, span, true);
    let value = builder.const_i32(version);
    builder.terminate(Terminator::Return(Some(value)));
    builder.function
}

// ---------------------------------------------------------------------------
// Hand-written assembly blocks
// ---------------------------------------------------------------------------

/// Append `tess_abi_info` and the invalid-argument message strings. MIR
/// aggregate returns use a hidden sret pointer, so this one C-ABI view
/// function is emitted directly: SysV returns `{data,len}` in `rax:rdx`;
/// Win64 returns aggregates larger than 8 bytes through the hidden pointer
/// in `rcx` (M22Q).
fn append_abi_info(
    assembly: &mut String,
    manifest_json: &str,
    messages: &BTreeSet<&'static str>,
    windows: bool,
) {
    assembly.push_str("\n\t.text\n");
    assembly.push_str("\t.globl tess_abi_info\n");
    assembly.push_str("\t.type tess_abi_info, @function\n");
    assembly.push_str("tess_abi_info:\n");
    if windows {
        assembly.push_str("\tmovq %rcx, %rax\n");
        assembly.push_str("\tleaq .Ltess_abi_info_json(%rip), %rdx\n");
        assembly.push_str("\tmovq %rdx, 0(%rcx)\n");
        let _ = writeln!(assembly, "\tmovq ${}, %rdx", manifest_json.len());
        assembly.push_str("\tmovq %rdx, 8(%rcx)\n");
    } else {
        assembly.push_str("\tleaq .Ltess_abi_info_json(%rip), %rax\n");
        let _ = writeln!(assembly, "\tmovq ${}, %rdx", manifest_json.len());
    }
    assembly.push_str("\tret\n");
    assembly.push_str("\t.section .rodata\n");
    emit_bytes(
        assembly,
        ".Ltess_abi_info_json",
        manifest_json.as_bytes(),
        false,
    );
    for message in messages {
        let label = message_label(message);
        emit_bytes(assembly, label, message.as_bytes(), true);
    }
}

fn emit_bytes(assembly: &mut String, label: &str, bytes: &[u8], nul: bool) {
    let _ = writeln!(assembly, "{label}:");
    assembly.push_str("\t.byte ");
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            assembly.push_str(", ");
        }
        let _ = write!(assembly, "{byte}");
    }
    if nul {
        if !bytes.is_empty() {
            assembly.push_str(", ");
        }
        assembly.push('0');
    }
    if bytes.is_empty() && !nul {
        assembly.push('0');
    }
    assembly.push('\n');
}
