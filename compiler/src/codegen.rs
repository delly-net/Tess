//! M3 native code generation.
//!
//! The generator lowers the AST directly to LLVM IR (still no separate MIR)
//! and links it with the C runtime (`runtime.c`).
//!
//! M2 subset: `Int*`/`Bool`/`String`, functions, `let`/assignment,
//! `if`/`while`, `break`/`continue`, `return`, arithmetic, comparisons,
//! short-circuit logic, integer casts, `print`/`eprint`/`eprintln`/`format`/
//! `panic`/`assert`, and the minimal String methods.
//!
//! M3 adds: structs, enums, `match`, arrays and `for`, `Option`/`Result`/`?`,
//! generic monomorphisation, trait/impl methods with static dispatch, a small
//! standard runtime (`std::cli`, `std::fs`, `Error`) and `tess test` runners.
//!
//! Types come from the M1 checker (`check::TypeTable`); the generator does not
//! re-implement inference. Generic values are monomorphised on demand.

// Diagnostics are intentionally rich (notes, fixes, spans); boxing every error
// value would complicate the lowering code for little practical benefit.
#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::debug_info::{
    AsDIScope, DICompileUnit, DIFile, DIFlags, DIFlagsConstants, DISubprogram, DWARFEmissionKind,
    DWARFSourceLanguage, DebugInfoBuilder,
};
use inkwell::module::{FlagBehavior, Module};
use inkwell::types::{
    BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType, IntType, StructType,
};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FloatValue, FunctionValue, IntValue,
    PointerValue, ValueKind,
};
use inkwell::{AddressSpace, FloatPredicate, GlobalVisibility, IntPredicate};

use crate::ast::{
    AssignOp, BinaryOp, Block, ConstDecl, Decl, EnumDecl, Expr, ExprKind, FieldInit, FnDecl,
    ForStmt, ImplDecl, MatchStmt, Param, Pattern, PatternKind, Program, Stmt, StructDecl, TestDecl,
    TraitDecl, TypeAliasDecl, TypeExpr, TypeExprKind, UnaryOp,
};
use crate::check::TypeTable;
use crate::diagnostic::{Diagnostic, Severity};
use crate::span::Span;
use crate::ty::{FloatTy, IntTy, Ty};

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// A value produced by code generation.
#[derive(Debug, Clone)]
struct CValue<'ctx> {
    ty: Ty,
    val: Option<BasicValueEnum<'ctx>>,
    /// True when the value owns one String reference that must be released.
    owned: bool,
}

impl<'ctx> CValue<'ctx> {
    fn unit() -> Self {
        Self {
            ty: Ty::Unit,
            val: None,
            owned: false,
        }
    }

    fn int(ty: IntTy, value: IntValue<'ctx>) -> Self {
        Self {
            ty: Ty::Int(ty),
            val: Some(value.into()),
            owned: false,
        }
    }

    fn boolean(value: IntValue<'ctx>) -> Self {
        Self {
            ty: Ty::Bool,
            val: Some(value.into()),
            owned: false,
        }
    }

    fn float(ty: FloatTy, value: FloatValue<'ctx>) -> Self {
        Self {
            ty: Ty::Float(ty),
            val: Some(value.into()),
            owned: false,
        }
    }

    fn char(value: IntValue<'ctx>) -> Self {
        Self {
            ty: Ty::Char,
            val: Some(value.into()),
            owned: false,
        }
    }

    fn string(value: PointerValue<'ctx>, owned: bool) -> Self {
        Self {
            ty: Ty::String,
            val: Some(value.into()),
            owned,
        }
    }

    fn composite(ty: Ty, value: PointerValue<'ctx>) -> Self {
        Self {
            ty,
            val: Some(value.into()),
            owned: false,
        }
    }

    /// A freshly allocated composite value that owns its nested references.
    fn owned_composite(ty: Ty, value: PointerValue<'ctx>) -> Self {
        Self {
            ty,
            val: Some(value.into()),
            owned: true,
        }
    }

    fn raw(ty: Ty, value: BasicValueEnum<'ctx>) -> Self {
        Self {
            ty,
            val: Some(value),
            owned: false,
        }
    }

    fn basic(&self) -> BasicValueEnum<'ctx> {
        self.val.expect("value is present")
    }

    fn int_value(&self) -> IntValue<'ctx> {
        self.basic().into_int_value()
    }

    fn float_value(&self) -> FloatValue<'ctx> {
        self.basic().into_float_value()
    }

    fn pointer(&self) -> PointerValue<'ctx> {
        self.basic().into_pointer_value()
    }
}

/// Value type category used for LLVM layout decisions.
fn is_composite(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Struct(_, _)
            | Ty::Enum(_, _)
            | Ty::Option(_)
            | Ty::Result(_, _)
            | Ty::Array(_)
            | Ty::ArrayN(_, _)
    )
}

fn is_reference(ty: &Ty) -> bool {
    matches!(ty, Ty::Ref { .. })
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<Ty>,
    ret: Ty,
}

#[derive(Debug, Clone)]
struct VarSlot<'ctx> {
    ty: Ty,
    ptr: PointerValue<'ctx>,
    mutable: bool,
}

#[derive(Debug, Default)]
struct Scope<'ctx> {
    vars: HashMap<String, VarSlot<'ctx>>,
}

#[derive(Debug, Clone, Copy)]
struct LoopInfo<'ctx> {
    break_bb: inkwell::basic_block::BasicBlock<'ctx>,
    continue_bb: inkwell::basic_block::BasicBlock<'ctx>,
    scope_depth: usize,
}

#[derive(Debug, Clone)]
struct FieldInst {
    name: String,
    ty: Ty,
    default: Option<Expr>,
}

#[derive(Debug, Clone)]
struct StructInst {
    fields: Vec<FieldInst>,
}

#[derive(Debug, Clone)]
struct VariantInst {
    name: String,
    fields: Vec<Ty>,
}

#[derive(Debug, Clone)]
struct EnumInst {
    variants: Vec<VariantInst>,
}

#[derive(Debug, Clone, Copy)]
struct MethodRef<'p> {
    decl: &'p FnDecl,
    impl_decl: &'p ImplDecl,
}

#[derive(Debug, Clone)]
enum PatternCondition {
    Tag {
        path: Vec<(usize, usize)>,
        tag: usize,
    },
    Literal {
        path: Vec<(usize, usize)>,
        lit: Box<Expr>,
    },
}

#[derive(Debug, Clone)]
struct PatternBinding {
    name: String,
    ty: Ty,
    path: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Default)]
struct PatternPlan {
    conditions: Vec<PatternCondition>,
    bindings: Vec<PatternBinding>,
}

/// Error raised while lowering. It always carries a structured diagnostic.
type GResult<T> = Result<T, Diagnostic>;

#[derive(Debug)]
pub enum BuildError {
    Diagnostics(Vec<Diagnostic>),
    Message(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Diagnostics(diagnostics) => {
                write!(f, "{} code generation error(s)", diagnostics.len())
            }
            BuildError::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for BuildError {}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Generate LLVM IR text for a parsed program.
///
/// Runs the M1 checker to recover expression types, so callers that already
/// checked the program should use [`generate_llvm_typed`] instead.
pub fn generate_llvm(program: &Program, module_name: &str) -> Result<String, Vec<Diagnostic>> {
    let (diagnostics, table) = crate::check::check_program_typed(program);
    if diagnostics
        .iter()
        .any(|diagnostic| matches!(diagnostic.severity, Severity::Error))
    {
        return Err(diagnostics);
    }
    generate_llvm_typed(program, module_name, &table)
}

/// M4 code generation switches.
#[derive(Debug, Clone, Default)]
pub struct CodegenOptions {
    /// Emit DWARF line tables and function scopes.
    pub debug: bool,
    /// Print runtime panics as JSON Lines (§7.3 fields).
    pub json_errors: bool,
    /// Source file path used in panic locations and DWARF.
    pub source_file: String,
    /// Extra arguments forwarded verbatim to the `clang` link step (e.g. a
    /// Windows `.res` file produced from an icon/version resource script).
    pub link_args: Vec<String>,
    /// M11: emit a shared library (no `main`) with hidden internal symbols.
    pub cdylib: bool,
    /// v0.4: module key -> module id. Canonical names (`math::add`) of
    /// non-root modules receive the `tess_m<id>_fn_` / `tess_m<id>_m_`
    /// symbol prefixes; the root module is absent and keeps the existing
    /// `tess_fn_` / `tess_m_` names.
    pub module_ids: HashMap<String, u32>,
    /// M12: canonical Tess name -> C symbol for compiler-generated extern
    /// declarations (plugin bridges). These functions are declared, not
    /// compiled.
    pub extern_symbols: HashMap<String, String>,
    /// M12: generated C bridge linked into the host executable.
    pub bridge_c: Option<String>,
    /// M12: the host loads plugins dynamically (adds `-ldl` on Linux).
    pub dynamic_plugins: bool,
}

/// Generate LLVM IR text for a program whose types are already known.
pub fn generate_llvm_typed(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
) -> Result<String, Vec<Diagnostic>> {
    generate_llvm_typed_with(program, module_name, table, &CodegenOptions::default())
}

/// Like [`generate_llvm_typed`], with M4 options.
pub fn generate_llvm_typed_with(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    generate_in_context(program, module_name, table, false, options)
}

/// Generate a test runner: every `test` block becomes a function selected by
/// the first program argument.
pub fn generate_test_runner(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
) -> Result<String, Vec<Diagnostic>> {
    generate_test_runner_with(program, module_name, table, &CodegenOptions::default())
}

/// Like [`generate_test_runner`], with M4 options.
pub fn generate_test_runner_with(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    generate_in_context(program, module_name, table, true, options)
}

fn generate_in_context(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
    test_mode: bool,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let context = Context::create();
    let module = context.create_module(module_name);
    let builder = context.create_builder();
    let alloca_builder = context.create_builder();

    let mut generator = Generator::new(
        &context,
        module,
        builder,
        alloca_builder,
        table,
        program,
        test_mode,
        options.clone(),
    );

    if let Err(diagnostic) = generator.run() {
        return Err(vec![diagnostic]);
    }

    if let Err(message) = generator.module.verify() {
        return Err(vec![Diagnostic::error(
            "E4008",
            format!("internal error: generated invalid LLVM module: {message}"),
            program.span,
        )]);
    }

    Ok(generator.module.print_to_string().to_string())
}

/// Build a native executable for `program` by compiling the generated IR with
/// `clang` and linking the Tess runtime.
pub fn build_executable(
    program: &Program,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
) -> Result<PathBuf, BuildError> {
    let (diagnostics, table) = crate::check::check_program_typed(program);
    if diagnostics
        .iter()
        .any(|diagnostic| matches!(diagnostic.severity, Severity::Error))
    {
        return Err(BuildError::Diagnostics(diagnostics));
    }
    build_executable_typed(program, &table, source_path, output, emit_llvm)
}

pub fn build_executable_typed(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
) -> Result<PathBuf, BuildError> {
    build_executable_typed_with(
        program,
        table,
        source_path,
        output,
        emit_llvm,
        &CodegenOptions {
            source_file: source_path.to_string_lossy().to_string(),
            ..CodegenOptions::default()
        },
    )
}

/// M11: generate IR for a cdylib (no `main`, hidden internal symbols).
pub fn generate_library_ir(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let mut options = options.clone();
    options.cdylib = true;
    generate_llvm_typed_with(program, module_name, table, &options)
}

/// M11: build a shared library plus its generated C wrappers.
pub fn build_shared_library_typed_with(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
    options: &CodegenOptions,
    export_c: &str,
    info_c: &str,
) -> Result<PathBuf, BuildError> {
    let module_name = module_name(source_path);
    let ir = generate_library_ir(program, &module_name, table, options)
        .map_err(BuildError::Diagnostics)?;
    link_shared_with_clang(&ir, output, emit_llvm, options, export_c, info_c)
}

fn link_shared_with_clang(
    ir: &str,
    output: &Path,
    emit_llvm: bool,
    options: &CodegenOptions,
    export_c: &str,
    info_c: &str,
) -> Result<PathBuf, BuildError> {
    if emit_llvm {
        let ll_path = output.with_extension("ll");
        fs::write(&ll_path, ir).map_err(|err| {
            BuildError::Message(format!("cannot write {}: {err}", ll_path.display()))
        })?;
    }

    let clang = find_clang().ok_or_else(|| {
        BuildError::Message(
            "clang not found; install LLVM 23.1 or set TESS_CLANG to clang.exe".to_string(),
        )
    })?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("tess-lib-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        BuildError::Message(format!("cannot create {}: {err}", temp_dir.display()))
    })?;

    let ll_path = temp_dir.join("program.ll");
    let runtime_path = temp_dir.join("runtime.c");
    let exports_path = temp_dir.join("exports.c");
    let info_path = temp_dir.join("abi_info.c");
    fs::write(&ll_path, ir)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", ll_path.display())))?;
    fs::write(&runtime_path, include_str!("runtime.c")).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", runtime_path.display()))
    })?;
    fs::write(&exports_path, export_c).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", exports_path.display()))
    })?;
    fs::write(&info_path, info_c).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", info_path.display()))
    })?;

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };

    let import_lib = if cfg!(windows) {
        Some(output_abs.with_extension("lib"))
    } else {
        None
    };

    let attempt = run_clang_shared(
        &clang,
        &output_abs,
        &ll_path,
        &runtime_path,
        &exports_path,
        &info_path,
        options.debug,
        &options.link_args,
        import_lib.as_deref(),
        false,
    );
    let attempt = match attempt {
        Ok(()) => Ok(()),
        Err(first) => run_clang_shared(
            &clang,
            &output_abs,
            &ll_path,
            &runtime_path,
            &exports_path,
            &info_path,
            options.debug,
            &options.link_args,
            import_lib.as_deref(),
            true,
        )
        .map_err(|second| BuildError::Message(format!("{first}\n{second}"))),
    };

    if attempt.is_ok() {
        let _ = fs::remove_dir_all(&temp_dir);
    }
    attempt.map(|_| output_abs)
}

#[allow(clippy::too_many_arguments)]
fn run_clang_shared(
    clang: &Path,
    output: &Path,
    ll_path: &Path,
    runtime_path: &Path,
    exports_path: &Path,
    info_path: &Path,
    debug: bool,
    link_args: &[String],
    import_lib: Option<&Path>,
    gnu_implib: bool,
) -> Result<(), String> {
    let mut command = Command::new(clang);
    if debug {
        command.arg("-O0").arg("-g").arg("-gdwarf-4");
    } else {
        command.arg("-O2");
    }
    command.arg("-Wno-override-module");
    if cfg!(target_os = "windows") {
        command.arg("-shared");
        if let Some(import_lib) = import_lib {
            if gnu_implib {
                command.arg(format!("-Wl,--out-implib,{}", import_lib.display()));
            } else {
                command.arg(format!("-Wl,/implib:{}", import_lib.display()));
            }
        }
    } else if cfg!(target_os = "macos") {
        command.arg("-dynamiclib").arg("-fPIC");
    } else {
        command.arg("-shared").arg("-fPIC");
    }
    if !cfg!(target_os = "windows") {
        command.arg("-fvisibility=hidden");
    }
    command.arg("-DTESS_CDYLIB");
    command.arg("-o").arg(output);
    command.arg(ll_path);
    command.arg(exports_path);
    command.arg(info_path);
    command.arg(runtime_path);
    for arg in link_args {
        command.arg(arg);
    }
    let result = command
        .output()
        .map_err(|err| format!("failed to run {}: {err}", clang.display()))?;
    if result.status.success() {
        return Ok(());
    }
    Err(format!(
        "clang failed ({}):\n{}{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    ))
}

/// Like [`build_executable_typed`], with M4 code generation options.
pub fn build_executable_typed_with(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let module_name = module_name(source_path);
    let ir = generate_llvm_typed_with(program, &module_name, table, options)
        .map_err(BuildError::Diagnostics)?;
    link_with_clang(
        &ir,
        output,
        emit_llvm,
        options.debug,
        &options.link_args,
        options.bridge_c.as_deref(),
        options.dynamic_plugins,
    )
}

pub fn build_test_executable(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
) -> Result<PathBuf, BuildError> {
    build_test_executable_with(
        program,
        table,
        source_path,
        output,
        emit_llvm,
        &CodegenOptions {
            source_file: source_path.to_string_lossy().to_string(),
            ..CodegenOptions::default()
        },
    )
}

/// Like [`build_test_executable`], with M4 code generation options.
pub fn build_test_executable_with(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_llvm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let module_name = format!("{}_tests", module_name(source_path));
    let ir = generate_test_runner_with(program, &module_name, table, options)
        .map_err(BuildError::Diagnostics)?;
    link_with_clang(
        &ir,
        output,
        emit_llvm,
        options.debug,
        &options.link_args,
        options.bridge_c.as_deref(),
        options.dynamic_plugins,
    )
}

fn module_name(source_path: &Path) -> String {
    source_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("tess_program")
        .to_string()
}

fn link_with_clang(
    ir: &str,
    output: &Path,
    emit_llvm: bool,
    debug: bool,
    link_args: &[String],
    bridge_c: Option<&str>,
    dynamic_plugins: bool,
) -> Result<PathBuf, BuildError> {
    if emit_llvm {
        let ll_path = output.with_extension("ll");
        fs::write(&ll_path, ir).map_err(|err| {
            BuildError::Message(format!("cannot write {}: {err}", ll_path.display()))
        })?;
    }

    let clang = find_clang().ok_or_else(|| {
        BuildError::Message(
            "clang not found; install LLVM 23.1 or set TESS_CLANG to clang.exe".to_string(),
        )
    })?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("tess-build-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        BuildError::Message(format!("cannot create {}: {err}", temp_dir.display()))
    })?;

    let ll_path = temp_dir.join("program.ll");
    let runtime_path = temp_dir.join("runtime.c");
    fs::write(&ll_path, ir)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", ll_path.display())))?;
    fs::write(&runtime_path, include_str!("runtime.c")).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", runtime_path.display()))
    })?;
    let bridge_path = if let Some(bridge) = bridge_c {
        let path = temp_dir.join("tess_plugins.c");
        fs::write(&path, bridge).map_err(|err| {
            BuildError::Message(format!("cannot write {}: {err}", path.display()))
        })?;
        Some(path)
    } else {
        None
    };

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };

    let attempt = run_clang(
        &clang,
        &output_abs,
        &ll_path,
        &runtime_path,
        bridge_path.as_deref(),
        false,
        debug,
        link_args,
        dynamic_plugins,
    );
    let attempt = match attempt {
        Ok(()) => Ok(()),
        Err(first) => run_clang(
            &clang,
            &output_abs,
            &ll_path,
            &runtime_path,
            bridge_path.as_deref(),
            true,
            debug,
            link_args,
            dynamic_plugins,
        )
        .map_err(|second| BuildError::Message(format!("{first}\n{second}"))),
    };

    if attempt.is_ok() {
        let _ = fs::remove_dir_all(&temp_dir);
    }

    attempt.map(|_| output_abs)
}

#[allow(clippy::too_many_arguments)]
fn run_clang(
    clang: &Path,
    output: &Path,
    ll_path: &Path,
    runtime_path: &Path,
    bridge_path: Option<&Path>,
    use_lld: bool,
    debug: bool,
    link_args: &[String],
    dynamic_plugins: bool,
) -> Result<(), String> {
    let mut command = Command::new(clang);
    if debug {
        command.arg("-O0").arg("-g").arg("-gdwarf-4");
    } else {
        command.arg("-O2");
    }
    command.arg("-Wno-override-module");
    if use_lld {
        command.arg("-fuse-ld=lld");
    }
    command.arg("-o").arg(output).arg(ll_path).arg(runtime_path);
    if let Some(bridge) = bridge_path {
        command.arg(bridge);
    }
    if dynamic_plugins && !cfg!(windows) && !cfg!(target_os = "macos") {
        command.arg("-ldl");
    }
    for arg in link_args {
        command.arg(arg);
    }
    let result = command
        .output()
        .map_err(|err| format!("failed to run {}: {err}", clang.display()))?;

    if result.status.success() {
        return Ok(());
    }

    Err(format!(
        "clang failed ({}):\n{}{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    ))
}

/// Locate a `clang` executable suitable for linking generated code.
pub fn find_clang() -> Option<PathBuf> {
    if let Some(path) = env::var_os("TESS_CLANG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    for var in ["TESS_LLVM_PREFIX", "LLVM_SYS_231_PREFIX"] {
        if let Some(prefix) = env::var_os(var) {
            let candidate = PathBuf::from(prefix).join("bin").join("clang.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let default = PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe");
    if default.is_file() {
        return Some(default);
    }

    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            for name in ["clang.exe", "clang"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

fn unsupported<T>(what: &str, span: Span) -> GResult<T> {
    Err(Diagnostic::error(
        "E4008",
        format!("code generation does not support {what} yet"),
        span,
    ))
}

fn error_at<T>(code: &'static str, message: impl Into<String>, span: Span) -> GResult<T> {
    Err(Diagnostic::error(code, message, span))
}

/// Sanitised, deterministic key for a semantic type.
fn ty_key(ty: &Ty) -> String {
    let mut out = String::new();
    for ch in ty.to_string().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

fn subst_ty(ty: &Ty, subst: &HashMap<String, Ty>) -> Ty {
    match ty {
        Ty::Generic(name) => subst.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Ty::Array(inner) => Ty::Array(Box::new(subst_ty(inner, subst))),
        Ty::ArrayN(inner, len) => Ty::ArrayN(Box::new(subst_ty(inner, subst)), *len),
        Ty::Option(inner) => Ty::Option(Box::new(subst_ty(inner, subst))),
        Ty::Result(a, b) => Ty::Result(Box::new(subst_ty(a, subst)), Box::new(subst_ty(b, subst))),
        Ty::Ref { mutable, inner } => Ty::Ref {
            mutable: *mutable,
            inner: Box::new(subst_ty(inner, subst)),
        },
        Ty::Fn(params, ret) => Ty::Fn(
            params.iter().map(|p| subst_ty(p, subst)).collect(),
            Box::new(subst_ty(ret, subst)),
        ),
        Ty::Struct(name, args) => Ty::Struct(
            name.clone(),
            args.iter().map(|a| subst_ty(a, subst)).collect(),
        ),
        Ty::Enum(name, args) => Ty::Enum(
            name.clone(),
            args.iter().map(|a| subst_ty(a, subst)).collect(),
        ),
        _ => ty.clone(),
    }
}

// ---------------------------------------------------------------------------
// Generator
// ---------------------------------------------------------------------------

struct Generator<'ctx, 'p> {
    context: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    alloca_builder: Builder<'ctx>,
    table: TypeTable,
    program: &'p Program,
    test_mode: bool,
    options: CodegenOptions,
    di_builder: Option<DebugInfoBuilder<'ctx>>,
    di_file: Option<DIFile<'ctx>>,
    di_cu: Option<DICompileUnit<'ctx>>,
    di_subprogram: Option<DISubprogram<'ctx>>,
    source_file_ptr: Option<PointerValue<'ctx>>,

    structs: HashMap<String, &'p StructDecl>,
    enums: HashMap<String, &'p EnumDecl>,
    traits: HashMap<String, &'p TraitDecl>,
    impls: Vec<&'p ImplDecl>,
    functions_decl: HashMap<String, &'p FnDecl>,
    consts: HashMap<String, &'p ConstDecl>,
    aliases: HashMap<String, &'p TypeAliasDecl>,
    imports: HashMap<String, String>,
    tests: Vec<&'p TestDecl>,

    functions: HashMap<String, FunctionValue<'ctx>>,
    fn_sigs: HashMap<String, FnSig>,
    runtime: HashMap<String, FunctionValue<'ctx>>,
    compiling: HashSet<String>,
    lambda_seq: usize,
    /// Names visible outside the lambda currently being compiled. Only set
    /// while lowering a lambda body; an undefined name that matches one of
    /// these is rejected as an unsupported capture instead of `E3001`.
    lambda_captures: Option<HashSet<String>>,

    scopes: Vec<Scope<'ctx>>,
    loops: Vec<LoopInfo<'ctx>>,
    current_fn: Option<FunctionValue<'ctx>>,
    current_entry: Option<inkwell::basic_block::BasicBlock<'ctx>>,
    fn_ret: Ty,
    subst: HashMap<String, Ty>,
    self_ty: Option<Ty>,
}

impl<'ctx, 'p> Generator<'ctx, 'p> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        context: &'ctx Context,
        module: Module<'ctx>,
        builder: Builder<'ctx>,
        alloca_builder: Builder<'ctx>,
        table: &TypeTable,
        program: &'p Program,
        test_mode: bool,
        options: CodegenOptions,
    ) -> Self {
        Self {
            context,
            module,
            builder,
            alloca_builder,
            table: table.clone(),
            program,
            test_mode,
            options,
            di_builder: None,
            di_file: None,
            di_cu: None,
            di_subprogram: None,
            source_file_ptr: None,
            structs: HashMap::new(),
            enums: HashMap::new(),
            traits: HashMap::new(),
            impls: Vec::new(),
            functions_decl: HashMap::new(),
            consts: HashMap::new(),
            aliases: HashMap::new(),
            imports: HashMap::new(),
            tests: Vec::new(),
            functions: HashMap::new(),
            fn_sigs: HashMap::new(),
            runtime: HashMap::new(),
            compiling: HashSet::new(),
            lambda_seq: 0,
            lambda_captures: None,
            scopes: Vec::new(),
            loops: Vec::new(),
            current_fn: None,
            current_entry: None,
            fn_ret: Ty::Unit,
            subst: HashMap::new(),
            self_ty: None,
        }
    }

    fn run(&mut self) -> GResult<()> {
        self.collect_declarations();
        self.declare_runtime();
        if self.options.debug {
            self.init_debug_info();
        }
        self.define_program_functions()?;
        if self.options.cdylib {
            // M11: shared libraries export only the generated C wrappers.
            // Internal Tess functions stay in the module but are not visible
            // to loaders on ELF/macOS.
            for function in self.functions.values() {
                function
                    .as_global_value()
                    .set_visibility(GlobalVisibility::Hidden);
            }
        } else if self.test_mode {
            self.emit_test_runner()?;
        } else {
            self.emit_main_wrapper()?;
        }
        if let Some(builder) = self.di_builder.take() {
            builder.finalize();
        }
        Ok(())
    }

    fn init_debug_info(&mut self) {
        let version = self.context.i32_type().const_int(3, false);
        self.module
            .add_basic_value_flag("Debug Info Version", FlagBehavior::Warning, version);
        let source = if self.options.source_file.is_empty() {
            "<input>"
        } else {
            self.options.source_file.as_str()
        };
        let path = Path::new(source);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(source);
        let directory = path
            .parent()
            .map(|parent| parent.to_string_lossy().to_string())
            .filter(|parent| !parent.is_empty())
            .unwrap_or_else(|| ".".to_string());
        let (builder, compile_unit) = self.module.create_debug_info_builder(
            false,
            DWARFSourceLanguage::C,
            name,
            &directory,
            "tessc",
            false,
            "",
            0,
            "",
            DWARFEmissionKind::Full,
            0,
            false,
            false,
            "",
            "",
        );
        self.di_file = Some(compile_unit.get_file());
        self.di_cu = Some(compile_unit);
        self.di_builder = Some(builder);
    }

    fn begin_debug_function(
        &mut self,
        name: &str,
        key: &str,
        span: Span,
    ) -> Option<DISubprogram<'ctx>> {
        let builder = self.di_builder.as_ref()?;
        let compile_unit = self.di_cu?;
        let file = compile_unit.get_file();
        let line = span.start.line.max(1);
        let subroutine = builder.create_subroutine_type(file, None, &[], DIFlags::PUBLIC);
        let subprogram = builder.create_function(
            compile_unit.as_debug_info_scope(),
            name,
            Some(key),
            file,
            line,
            subroutine,
            true,
            true,
            line,
            DIFlags::PUBLIC,
            false,
        );
        self.di_subprogram = Some(subprogram);
        Some(subprogram)
    }

    fn emit_debug_location(&mut self, span: Span) {
        let Some(builder) = self.di_builder.as_ref() else {
            return;
        };
        let Some(subprogram) = self.di_subprogram else {
            return;
        };
        let location = builder.create_debug_location(
            self.context,
            span.start.line.max(1),
            span.start.column.max(1),
            subprogram.as_debug_info_scope(),
            None,
        );
        self.builder.set_current_debug_location(location);
    }

    fn source_file_pointer(&mut self) -> PointerValue<'ctx> {
        if let Some(pointer) = self.source_file_ptr {
            return pointer;
        }
        let file = if self.options.source_file.is_empty() {
            "<input>"
        } else {
            self.options.source_file.as_str()
        };
        let global = self
            .builder
            .build_global_string_ptr(file, "tess.src.file")
            .expect("source file global");
        let pointer = global.as_pointer_value();
        self.source_file_ptr = Some(pointer);
        pointer
    }

    /// Record the current source location for runtime panic reports.
    fn emit_set_loc(&mut self, span: Span) {
        let file = self.source_file_pointer();
        let i32_ty = self.context.i32_type();
        let line = i32_ty.const_int(span.start.line as u64, false);
        let column = i32_ty.const_int(span.start.column as u64, false);
        self.call_runtime_void("tess_set_loc", &[file.into(), line.into(), column.into()]);
    }

    fn emit_frame_push(&mut self, name: &str, line: u32) {
        let global = self
            .builder
            .build_global_string_ptr(name, "tess.frame.name")
            .expect("frame name global");
        let i32_ty = self.context.i32_type();
        let line = i32_ty.const_int(line as u64, false);
        self.call_runtime_void(
            "tess_frame_push",
            &[global.as_pointer_value().into(), line.into()],
        );
    }

    fn emit_frame_pop(&mut self) {
        self.call_runtime_void("tess_frame_pop", &[]);
    }

    fn emit_json_errors_flag(&mut self) {
        if self.options.json_errors {
            let i32_ty = self.context.i32_type();
            self.call_runtime_void("tess_set_json_errors", &[i32_ty.const_int(1, false).into()]);
        }
    }

    fn collect_declarations(&mut self) {
        for decl in &self.program.decls {
            match decl {
                Decl::Import(import) => {
                    if let Some(full) = import.module_full() {
                        if let Some(alias) = import.alias_name() {
                            self.imports.insert(alias.name.clone(), full);
                        }
                    }
                }
                Decl::Struct(item) => {
                    self.structs.insert(item.name.name.clone(), item);
                }
                Decl::Enum(item) => {
                    self.enums.insert(item.name.name.clone(), item);
                }
                Decl::Trait(item) => {
                    self.traits.insert(item.name.name.clone(), item);
                }
                Decl::Impl(item) => self.impls.push(item),
                Decl::Fn(item) => {
                    self.functions_decl.insert(item.name.name.clone(), item);
                }
                Decl::Const(item) => {
                    self.consts.insert(item.name.name.clone(), item);
                }
                Decl::TypeAlias(item) => {
                    self.aliases.insert(item.name.name.clone(), item);
                }
                Decl::Test(item) => self.tests.push(item),
            }
        }
    }

    // ------------------------------------------------------------------
    // Runtime declarations
    // ------------------------------------------------------------------

    fn declare_runtime(&mut self) {
        let ptr = self.ptr_type().as_basic_type_enum();
        let i64_ty = self.context.i64_type().as_basic_type_enum();
        let i32_ty = self.context.i32_type().as_basic_type_enum();
        let f64_ty = self.context.f64_type().as_basic_type_enum();
        let f32_ty = self.context.f32_type().as_basic_type_enum();

        self.declare_runtime_fn("tess_str_new", Some(ptr), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_str_retain", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_release", None, &[ptr]);
        self.declare_runtime_fn("tess_str_concat", Some(ptr), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_eq", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_cmp", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_len", Some(i64_ty), &[ptr]);
        self.declare_runtime_fn("tess_str_data", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_contains", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_starts_with", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_ends_with", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_trim", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_to_upper", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_to_lower", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_chars", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_i64_to_str", Some(ptr), &[i64_ty]);
        self.declare_runtime_fn("tess_bool_to_str", Some(ptr), &[i32_ty]);
        self.declare_runtime_fn("tess_f64_to_str", Some(ptr), &[f64_ty]);
        self.declare_runtime_fn("tess_f32_to_str", Some(ptr), &[f32_ty]);
        self.declare_runtime_fn("tess_char_to_str", Some(ptr), &[i32_ty]);
        self.declare_runtime_fn("tess_char_code", Some(i32_ty), &[ptr]);
        self.declare_runtime_fn("tess_print", None, &[ptr]);
        self.declare_runtime_fn("tess_eprint", None, &[ptr]);
        self.declare_runtime_fn("tess_eprintln", None, &[ptr]);
        self.declare_runtime_fn("tess_panic", None, &[ptr]);
        self.declare_runtime_fn("tess_panic_overflow", None, &[]);
        self.declare_runtime_fn("tess_panic_div_zero", None, &[]);
        self.declare_runtime_fn("tess_exit", None, &[i32_ty]);

        self.declare_runtime_fn("tess_alloc", Some(ptr), &[i64_ty]);
        self.declare_runtime_fn("tess_free", None, &[ptr]);
        self.declare_runtime_fn("tess_array_clone", Some(ptr), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_array_buf_new", Some(ptr), &[i64_ty, i64_ty, i32_ty]);
        self.declare_runtime_fn(
            "tess_array_buf_reserve",
            Some(ptr),
            &[ptr, i64_ty, i64_ty, i64_ty, i32_ty],
        );
        self.declare_runtime_fn("tess_array_ensure_unique", None, &[ptr, i64_ty, i32_ty]);
        self.declare_runtime_fn("tess_array_release", None, &[ptr]);
        self.declare_runtime_fn("tess_array_release_temp", None, &[ptr]);
        self.declare_runtime_fn("tess_set_args", None, &[i32_ty, ptr]);
        self.declare_runtime_fn("tess_cli_args", Some(ptr), &[]);
        self.declare_runtime_fn("tess_cstr_len", Some(i64_ty), &[ptr]);
        self.declare_runtime_fn("tess_last_error", Some(ptr), &[]);
        self.declare_runtime_fn("tess_report_error", None, &[ptr]);
        self.declare_runtime_fn("tess_fs_read_text", Some(ptr), &[ptr, i64_ty, ptr]);
        self.declare_runtime_fn(
            "tess_fs_write_text",
            Some(i32_ty),
            &[ptr, i64_ty, ptr, i64_ty],
        );
        self.declare_runtime_fn("tess_fs_copy", Some(i32_ty), &[ptr, i64_ty, ptr, i64_ty]);
        self.declare_runtime_fn("tess_fs_exists", Some(i32_ty), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_test_index", Some(i64_ty), &[i32_ty, ptr]);

        // M4: structured panic context and Tess stack frames.
        self.declare_runtime_fn("tess_set_loc", None, &[ptr, i32_ty, i32_ty]);
        self.declare_runtime_fn("tess_set_json_errors", None, &[i32_ty]);
        self.declare_runtime_fn("tess_frame_push", None, &[ptr, i32_ty]);
        self.declare_runtime_fn("tess_frame_pop", None, &[]);
        self.declare_runtime_fn("tess_panic_bounds", None, &[i64_ty, i64_ty]);

        // M4: standard library primitives (§8 CLI subset).
        self.declare_runtime_fn("tess_cli_env", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_fs_is_dir", Some(i32_ty), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_fs_remove", Some(i32_ty), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_fs_list_dir", Some(ptr), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_io_read_line", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_io_std_handle", Some(i64_ty), &[i32_ty]);
        self.declare_runtime_fn("tess_io_write", Some(i32_ty), &[i64_ty, ptr]);
        self.declare_runtime_fn("tess_io_flush", Some(i32_ty), &[i64_ty]);
        self.declare_runtime_fn("tess_process_run", Some(ptr), &[ptr, i64_ty, ptr]);
        self.declare_runtime_fn("tess_proc_spawn", Some(i64_ty), &[ptr, i64_ty, ptr]);
        self.declare_runtime_fn("tess_proc_read_chunk", Some(ptr), &[i64_ty, i64_ty, ptr]);
        self.declare_runtime_fn("tess_proc_write_str", Some(i32_ty), &[i64_ty, ptr]);
        self.declare_runtime_fn("tess_proc_close_stdin", None, &[i64_ty]);
        self.declare_runtime_fn("tess_proc_wait", Some(i64_ty), &[i64_ty]);
        self.declare_runtime_fn("tess_stdio_poll", Some(i32_ty), &[i64_ty, i32_ty]);
        self.declare_runtime_fn("tess_stdin_read_chunk", Some(ptr), &[i64_ty, ptr]);
        self.declare_runtime_fn("tess_stdout_write_str", Some(i32_ty), &[ptr]);
        self.declare_runtime_fn("tess_str_byte_slice", Some(ptr), &[ptr, i64_ty, i64_ty]);
        self.declare_runtime_fn("tess_str_byte_find", Some(i64_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_path_join", Some(ptr), &[ptr, ptr]);
        self.declare_runtime_fn("tess_path_basename", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_path_dirname", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_path_extension", Some(ptr), &[ptr]);
        self.declare_runtime_fn("tess_str_split", Some(ptr), &[ptr, ptr]);
        self.declare_runtime_fn("tess_str_parse_int", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn(
            "tess_array_slice",
            Some(ptr),
            &[ptr, i64_ty, i64_ty, i64_ty, i32_ty],
        );
        self.declare_runtime_fn(
            "tess_array_contains_int",
            Some(i32_ty),
            &[ptr, i64_ty, i64_ty],
        );
        self.declare_runtime_fn("tess_array_contains_str", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_array_contains_ptr", Some(i32_ty), &[ptr, ptr]);
        self.declare_runtime_fn("tess_array_sort", None, &[ptr, i64_ty, i32_ty]);
        // M12: `std::dynlib` inspection API.
        self.declare_runtime_fn("tess_dynlib_open", Some(ptr), &[ptr, i64_ty]);
        self.declare_runtime_fn("tess_dynlib_abi_version", Some(i64_ty), &[ptr]);
        self.declare_runtime_fn("tess_dynlib_info", Some(ptr), &[ptr, ptr]);
        self.declare_runtime_fn("tess_dynlib_has_symbol", Some(i32_ty), &[ptr, ptr, i64_ty]);
        self.declare_runtime_fn("tess_dynlib_last_error", Some(ptr), &[ptr, ptr]);
        self.declare_runtime_fn("tess_dynlib_close", None, &[ptr]);
    }

    fn declare_runtime_fn(
        &mut self,
        name: &str,
        ret: Option<BasicTypeEnum<'ctx>>,
        params: &[BasicTypeEnum<'ctx>],
    ) {
        let params: Vec<BasicMetadataTypeEnum<'ctx>> =
            params.iter().map(|ty| (*ty).into()).collect();
        let fn_ty = match ret {
            Some(ret) => ret.fn_type(&params, false),
            None => self.context.void_type().fn_type(&params, false),
        };
        let function = self.module.add_function(name, fn_ty, None);
        self.runtime.insert(name.to_string(), function);
    }

    fn runtime_fn(&self, name: &str) -> FunctionValue<'ctx> {
        *self.runtime.get(name).expect("runtime function declared")
    }

    // ------------------------------------------------------------------
    // Function and method declarations
    // ------------------------------------------------------------------

    fn define_program_functions(&mut self) -> GResult<()> {
        for decl in self.program.decls.iter() {
            if let Decl::Fn(function) = decl {
                if function.generics.is_none() {
                    self.ensure_function(function, &HashMap::new())?;
                }
            }
        }
        Ok(())
    }

    /// LLVM symbol for a top-level function. Root-module names keep the
    /// historical `tess_fn_<name>`; canonical `key::name` names from the
    /// module loader become `tess_m<id>_fn_<name>`.
    fn function_symbol(&self, name: &str) -> String {
        if let Some((key, rest)) = name.split_once("::") {
            if let Some(id) = self.options.module_ids.get(key) {
                return format!("tess_m{id}_fn_{rest}");
            }
        }
        format!("tess_fn_{name}")
    }

    /// LLVM symbol for a method. Root-module types keep `tess_m_<type>_<method>`;
    /// non-root types become `tess_m<id>_m_<sanitized-type>_<method>`.
    fn method_symbol(&self, type_name: &str, method: &str) -> String {
        if let Some((key, _)) = type_name.split_once("::") {
            if let Some(id) = self.options.module_ids.get(key) {
                return format!("tess_m{id}_m_{}_{method}", sanitize_symbol(type_name));
            }
        }
        format!("tess_m_{type_name}_{method}")
    }

    fn ensure_function(
        &mut self,
        function: &'p FnDecl,
        subst: &HashMap<String, Ty>,
    ) -> GResult<FunctionValue<'ctx>> {
        let mut key = self.function_symbol(&function.name.name);
        if function.generics.is_some() {
            for generic in generics_of(function.generics.as_ref()) {
                let ty = subst.get(&generic).cloned().unwrap_or(Ty::Generic(generic));
                key.push('_');
                key.push_str(&ty_key(&ty));
            }
        }

        if let Some(value) = self.functions.get(&key) {
            return Ok(*value);
        }

        let saved = subst.clone();
        let params: Vec<Ty> = function
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => self.resolve_type_with(ty, &saved, self.self_ty.as_ref()),
                None => Ok(self.self_ty.clone().unwrap_or(Ty::Error)),
            })
            .collect::<GResult<Vec<_>>>()?;
        let ret = self.resolve_type_with(&function.ret, &saved, self.self_ty.as_ref())?;
        let fn_ty = self.function_type(&params, &ret);
        if let Some(symbol) = self
            .options
            .extern_symbols
            .get(&function.name.name)
            .cloned()
        {
            let value = self.module.add_function(&symbol, fn_ty, None);
            self.functions.insert(key.clone(), value);
            self.fn_sigs.insert(key, FnSig { params, ret });
            return Ok(value);
        }
        let value = self.module.add_function(&key, fn_ty, None);
        self.functions.insert(key.clone(), value);
        self.fn_sigs.insert(
            key.clone(),
            FnSig {
                params: params.clone(),
                ret: ret.clone(),
            },
        );

        if !self.compiling.insert(key.clone()) {
            return Ok(value);
        }
        self.compile_function_body(
            &function.params,
            &function.body,
            function.span,
            value,
            &params,
            &ret,
            &saved,
            &function.name.name,
        )?;
        self.compiling.remove(&key);
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_function_body(
        &mut self,
        params_ast: &[Param],
        body: &Block,
        span: Span,
        value: FunctionValue<'ctx>,
        params: &[Ty],
        ret: &Ty,
        subst: &HashMap<String, Ty>,
        display_name: &str,
    ) -> GResult<()> {
        let saved_block = self.builder.get_insert_block();
        let saved_fn = self.current_fn;
        let saved_entry = self.current_entry;
        let saved_ret = self.fn_ret.clone();
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_loops = std::mem::take(&mut self.loops);
        let saved_subst = std::mem::replace(&mut self.subst, subst.clone());
        let saved_self = self.self_ty.clone();

        let entry = self.context.append_basic_block(value, "entry");
        self.builder.position_at_end(entry);
        self.current_fn = Some(value);
        self.current_entry = Some(entry);
        self.fn_ret = ret.clone();
        self.scopes.push(Scope::default());

        let linkage = value
            .get_name()
            .to_str()
            .unwrap_or(display_name)
            .to_string();
        if let Some(subprogram) = self.begin_debug_function(display_name, &linkage, span) {
            value.set_subprogram(subprogram);
        }
        self.emit_debug_location(span);
        self.emit_frame_push(display_name, span.start.line);

        for (index, (param, ty)) in params_ast.iter().zip(params.iter()).enumerate() {
            let raw = value.get_nth_param(index as u32).expect("parameter value");
            let value = if *ty == Ty::String {
                self.call_runtime_value("tess_str_retain", &[raw])
                    .expect("retain returns a value")
            } else {
                raw
            };
            let alloca = self.entry_alloca(ty, &format!("param.{}", param.name.name));
            self.builder
                .build_store(alloca, value)
                .expect("store parameter");
            self.scopes[0].vars.insert(
                param.name.name.clone(),
                VarSlot {
                    ty: ty.clone(),
                    ptr: alloca,
                    mutable: matches!(ty, Ty::Ref { mutable: true, .. }),
                },
            );
        }

        self.compile_block(body)?;

        if !self.is_terminated() {
            self.emit_release_scope(0);
            self.emit_default_return(ret);
        }

        self.scopes = saved_scopes;
        self.loops = saved_loops;
        self.subst = saved_subst;
        self.self_ty = saved_self;
        self.current_fn = saved_fn;
        self.current_entry = saved_entry;
        self.fn_ret = saved_ret;
        if let Some(block) = saved_block {
            self.builder.position_at_end(block);
        }
        Ok(())
    }

    fn ensure_method_function(
        &mut self,
        method: &MethodRef<'p>,
        subst: &HashMap<String, Ty>,
        self_ty: &Ty,
    ) -> GResult<FunctionValue<'ctx>> {
        let type_name = self_ty_name(self_ty).unwrap_or("Self");
        let mut key = self.method_symbol(type_name, &method.decl.name.name);
        for generic in method_generics(method, self_ty) {
            let ty = subst.get(&generic).cloned().unwrap_or(Ty::Generic(generic));
            key.push('_');
            key.push_str(&ty_key(&ty));
        }

        if let Some(value) = self.functions.get(&key) {
            return Ok(*value);
        }

        let mut saved = subst.clone();
        saved.insert("Self".to_string(), self_ty.clone());
        let params: Vec<Ty> = method
            .decl
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => self.resolve_type_with(ty, &saved, Some(self_ty)),
                None => Ok(self_ty.clone()),
            })
            .collect::<GResult<Vec<_>>>()?;
        let ret = self.resolve_type_with(&method.decl.ret, &saved, Some(self_ty))?;
        let fn_ty = self.function_type(&params, &ret);
        let value = self.module.add_function(&key, fn_ty, None);
        self.functions.insert(key.clone(), value);
        self.fn_sigs.insert(
            key.clone(),
            FnSig {
                params: params.clone(),
                ret: ret.clone(),
            },
        );

        if !self.compiling.insert(key.clone()) {
            return Ok(value);
        }
        let saved_self = self.self_ty.replace(self_ty.clone());
        let display_name = format!("{type_name}.{}", method.decl.name.name);
        let result = self.compile_function_body(
            &method.decl.params,
            &method.decl.body,
            method.decl.span,
            value,
            &params,
            &ret,
            &saved,
            &display_name,
        );
        self.self_ty = saved_self;
        self.compiling.remove(&key);
        result?;
        Ok(value)
    }

    fn function_type(&self, params: &[Ty], ret: &Ty) -> FunctionType<'ctx> {
        let params: Vec<BasicMetadataTypeEnum<'ctx>> = params
            .iter()
            .map(|ty| self.llvm_value_type_or_i8(ty).into())
            .collect();
        match ret {
            Ty::Unit => self.context.void_type().fn_type(&params, false),
            ret => self
                .llvm_value_type(ret)
                .expect("supported return type")
                .fn_type(&params, false),
        }
    }

    /// Lower a lambda to a private function and return its function pointer.
    ///
    /// Only non-capturing lambdas are supported: the body is compiled with the
    /// enclosing scopes cleared, and a reference to an outer local is reported
    /// as `E4008` (see `lambda_captures`).
    fn compile_lambda(
        &mut self,
        params_ast: &[Param],
        body: &Block,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let ty = self.ty_of_span(span)?;
        let Ty::Fn(param_tys, ret_ty) = ty.clone() else {
            return unsupported("lambdas without a function type", span);
        };
        let name = format!("tess_lambda_{}", self.lambda_seq);
        self.lambda_seq += 1;
        let fn_ty = self.function_type(&param_tys, &ret_ty);
        let value = self.module.add_function(&name, fn_ty, None);

        let mut outer_names = HashSet::new();
        for scope in &self.scopes {
            outer_names.extend(scope.vars.keys().cloned());
        }
        let saved_captures = self.lambda_captures.replace(outer_names);
        let result = self.compile_function_body(
            params_ast,
            body,
            span,
            value,
            &param_tys,
            &ret_ty,
            &HashMap::new(),
            "lambda",
        );
        self.lambda_captures = saved_captures;
        result?;

        Ok(CValue::raw(
            Ty::Fn(param_tys, ret_ty),
            value.as_global_value().as_pointer_value().into(),
        ))
    }

    fn is_lambda_capture(&self, name: &str) -> bool {
        self.lambda_captures
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }

    fn capture_error<T>(&self, name: &str, span: Span) -> GResult<T> {
        if self.is_lambda_capture(name) {
            unsupported("lambdas that capture outer variables", span)
        } else {
            error_at("E3001", format!("undefined name `{name}`"), span)
        }
    }

    // ------------------------------------------------------------------
    // main / test wrappers
    // ------------------------------------------------------------------

    fn emit_main_wrapper(&mut self) -> GResult<()> {
        let Some(user_main) = self.functions.get("tess_fn_main").copied() else {
            return error_at("E3001", "missing `main` function", self.program.span);
        };
        let main_sig = self
            .fn_sigs
            .get("tess_fn_main")
            .expect("main signature")
            .clone();
        if !main_sig.params.is_empty() {
            return unsupported("`main` signatures with parameters", self.program.span);
        }

        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.ptr_type();
        let fn_ty = i32_ty.fn_type(&[i32_ty.into(), ptr_ty.into()], false);
        let wrapper = self.module.add_function("main", fn_ty, None);
        let entry = self.context.append_basic_block(wrapper, "entry");
        self.builder.position_at_end(entry);
        self.current_fn = Some(wrapper);
        self.current_entry = Some(entry);

        let argc = wrapper.get_nth_param(0).expect("argc");
        let argv = wrapper.get_nth_param(1).expect("argv");
        self.call_runtime_void("tess_set_args", &[argc, argv]);
        self.emit_json_errors_flag();

        let call = self
            .builder
            .build_call(user_main, &[], "main.call")
            .expect("call user main");

        match &main_sig.ret {
            Ty::Unit => {
                self.call_runtime_void("tess_exit", &[i32_ty.const_zero().into()]);
                self.builder.build_unreachable().expect("unreachable");
            }
            Ty::Result(_, err) => {
                let ValueKind::Basic(value) = call.try_as_basic_value() else {
                    return error_at("E4008", "`main` returned no value", self.program.span);
                };
                let result_ptr = value.into_pointer_value();
                let result_ty = Ty::Result(Box::new(Ty::Unit), err.clone());
                let tag = self.enum_tag(result_ptr, &result_ty, "main.tag")?;
                let is_ok = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, tag, i64_ty.const_zero(), "main.ok")
                    .expect("compare tag");

                let ok_bb = self.context.append_basic_block(wrapper, "main.ok");
                let err_bb = self.context.append_basic_block(wrapper, "main.err");
                self.builder
                    .build_conditional_branch(is_ok, ok_bb, err_bb)
                    .expect("branch on main result");

                self.builder.position_at_end(ok_bb);
                self.call_runtime_void("tess_exit", &[i32_ty.const_zero().into()]);
                self.builder.build_unreachable().expect("unreachable");

                self.builder.position_at_end(err_bb);
                let payload = self.enum_field_value(result_ptr, &result_ty, 1, 0, "main.err");
                let message = match (&payload.ty, payload.basic()) {
                    (Ty::Struct(name, _), BasicValueEnum::PointerValue(ptr)) if name == "Error" => {
                        let inst = self.struct_inst(&payload.ty)?;
                        let message_index = inst
                            .fields
                            .iter()
                            .position(|field| field.name == "message")
                            .unwrap_or(1);
                        let struct_ty = self.struct_llvm_ty(&payload.ty, &inst);
                        let field_ptr = self
                            .builder
                            .build_struct_gep(struct_ty, ptr, message_index as u32, "error.msg")
                            .expect("error message field");
                        let loaded = self
                            .builder
                            .build_load(self.ptr_type(), field_ptr, "error.msg")
                            .expect("load error message")
                            .into_pointer_value();
                        loaded
                    }
                    (Ty::String, BasicValueEnum::PointerValue(ptr)) => ptr,
                    _ => self.emit_string_literal("program failed").pointer(),
                };
                self.call_runtime_void("tess_report_error", &[message.into()]);
                self.call_runtime_void("tess_exit", &[i32_ty.const_int(1, false).into()]);
                self.builder.build_unreachable().expect("unreachable");
            }
            other => {
                return unsupported(&format!("`main` return type `{other}`"), self.program.span)
            }
        }

        Ok(())
    }

    fn emit_test_runner(&mut self) -> GResult<()> {
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.ptr_type();

        let mut test_functions = Vec::new();
        for (index, test) in self.tests.clone().into_iter().enumerate() {
            let key = format!("tess_test_{index}");
            let fn_ty = self.context.void_type().fn_type(&[], false);
            let value = self.module.add_function(&key, fn_ty, None);
            self.functions.insert(key.clone(), value);

            let saved_block = self.builder.get_insert_block();
            let saved_fn = self.current_fn;
            let saved_entry = self.current_entry;
            let saved_ret = self.fn_ret.clone();
            let saved_scopes = std::mem::take(&mut self.scopes);
            let saved_loops = std::mem::take(&mut self.loops);
            let saved_subst = std::mem::take(&mut self.subst);
            let saved_self = self.self_ty.clone();

            let entry = self.context.append_basic_block(value, "entry");
            self.builder.position_at_end(entry);
            self.current_fn = Some(value);
            self.current_entry = Some(entry);
            self.fn_ret = Ty::Unit;
            self.scopes.push(Scope::default());
            if let Some(subprogram) = self.begin_debug_function(&test.description, &key, test.span)
            {
                value.set_subprogram(subprogram);
            }
            self.emit_debug_location(test.span);
            self.emit_frame_push(&test.description, test.span.start.line);
            self.compile_block(&test.body)?;
            if !self.is_terminated() {
                self.emit_release_scope(0);
                self.emit_frame_pop();
                self.builder.build_return(None).expect("return from test");
            }

            self.scopes = saved_scopes;
            self.loops = saved_loops;
            self.subst = saved_subst;
            self.self_ty = saved_self;
            self.current_fn = saved_fn;
            self.current_entry = saved_entry;
            self.fn_ret = saved_ret;
            if let Some(block) = saved_block {
                self.builder.position_at_end(block);
            }
            test_functions.push(value);
        }

        let fn_ty = i32_ty.fn_type(&[i32_ty.into(), ptr_ty.into()], false);
        let wrapper = self.module.add_function("main", fn_ty, None);
        let entry = self.context.append_basic_block(wrapper, "entry");
        self.builder.position_at_end(entry);
        self.current_fn = Some(wrapper);
        self.current_entry = Some(entry);

        let argc = wrapper.get_nth_param(0).expect("argc");
        let argv = wrapper.get_nth_param(1).expect("argv");
        self.emit_json_errors_flag();
        let index = self
            .call_runtime_value("tess_test_index", &[argc, argv])
            .expect("test index")
            .into_int_value();

        let default_bb = self.context.append_basic_block(wrapper, "test.default");
        let mut cases = Vec::new();
        let mut blocks = Vec::new();
        for (case_index, function) in test_functions.iter().enumerate() {
            let block = self.context.append_basic_block(wrapper, "test.case");
            cases.push((i64_ty.const_int(case_index as u64, false), block));
            blocks.push((block, *function));
        }
        self.builder
            .build_switch(index, default_bb, &cases)
            .expect("switch on test index");

        for (block, function) in blocks {
            self.builder.position_at_end(block);
            self.builder
                .build_call(function, &[], "")
                .expect("call test");
            self.builder
                .build_return(Some(&i32_ty.const_zero()))
                .expect("return test ok");
        }

        self.builder.position_at_end(default_bb);
        self.builder
            .build_return(Some(&i32_ty.const_int(2, false)))
            .expect("return test missing");
        Ok(())
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn compile_block(&mut self, block: &Block) -> GResult<CValue<'ctx>> {
        self.scopes.push(Scope::default());
        for stmt in &block.stmts {
            self.ensure_open_block("stmt");
            self.emit_debug_location(stmt_span(stmt));
            self.compile_stmt(stmt)?;
        }

        let depth = self.scopes.len() - 1;
        if !self.is_terminated() {
            self.emit_release_scope(depth);
        }
        self.scopes.pop();
        Ok(CValue::unit())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> GResult<()> {
        match stmt {
            Stmt::Let(item) => {
                let declared = match &item.ty {
                    Some(ty) => Some(self.resolve_type(ty)?),
                    None => None,
                };
                let value = self.compile_expr(&item.value, declared.as_ref())?;
                let ty = match declared {
                    Some(ty) => ty,
                    None => value.ty.clone(),
                };
                if ty == Ty::Unit {
                    return unsupported("binding a Unit value", item.span);
                }
                let value = self.coerce(value, &ty, item.value.span)?;
                let value = self.ensure_owned(value);
                let alloca = self.entry_alloca(&ty, &format!("local.{}", item.name.name));
                self.builder
                    .build_store(alloca, value.basic())
                    .expect("store local");
                let scope = self.scopes.last_mut().expect("scope");
                scope.vars.insert(
                    item.name.name.clone(),
                    VarSlot {
                        ty,
                        ptr: alloca,
                        mutable: item.mutable,
                    },
                );
                Ok(())
            }
            Stmt::Expr(item) => {
                let value = self.compile_expr(&item.expr, None)?;
                self.release_temp(value);
                Ok(())
            }
            Stmt::Assign(item) => self.compile_assign(item),
            Stmt::If(item) => self.compile_if(
                &item.cond,
                &item.then_block,
                item.else_branch.as_ref(),
                item.span,
            ),
            Stmt::While(item) => self.compile_while(&item.cond, &item.body, item.span),
            Stmt::For(item) => self.compile_for(item),
            Stmt::Match(item) => self.compile_match(item),
            Stmt::Return(item) => self.compile_return(item.value.as_ref(), item.span),
            Stmt::Break(span) => self.compile_jump(true, *span),
            Stmt::Continue(span) => self.compile_jump(false, *span),
            Stmt::Block(block) => {
                self.compile_block(block)?;
                Ok(())
            }
        }
    }

    fn compile_assign(&mut self, item: &crate::ast::AssignStmt) -> GResult<()> {
        match item.op {
            AssignOp::Assign => {
                let (pointer, ty) = self.place_pointer(&item.target)?;
                let value = self.compile_expr(&item.value, Some(&ty))?;
                // Own the new value before releasing the old one: `xs = xs`
                // must clone the value while the source object is intact.
                let value = self.coerce(value, &ty, item.value.span)?;
                let value = self.ensure_owned(value);
                let simple_local =
                    matches!(&item.target.kind, ExprKind::Path(path) if path.segments.len() == 1);
                let field_target = matches!(&item.target.kind, ExprKind::Field { .. });
                // Release the previous value (both plain locals and struct
                // fields) after the new value is owned, so `s = s` / `s.f = s.f`
                // stay safe.
                if (simple_local || field_target) && self.ty_has_nested_arc(&ty) {
                    let old = self
                        .builder
                        .build_load(self.llvm_value_type_or_i8(&ty), pointer, "reassign.old")
                        .expect("load old value");
                    self.release_value(&ty, old);
                }
                self.builder
                    .build_store(pointer, value.basic())
                    .expect("store assignment");
                Ok::<(), Diagnostic>(())
            }
            op => {
                let (pointer, ty) = self.place_pointer(&item.target)?;
                let old = self
                    .builder
                    .build_load(self.llvm_value_type_or_i8(&ty), pointer, "old")
                    .expect("load assignment target");
                let old = CValue::raw(ty.clone(), old);
                let value = self.compile_expr(&item.value, Some(&ty))?;
                let value = self.coerce(value, &ty, item.value.span)?;
                let binary = match op {
                    AssignOp::AddAssign => BinaryOp::Add,
                    AssignOp::SubAssign => BinaryOp::Sub,
                    AssignOp::MulAssign => BinaryOp::Mul,
                    AssignOp::DivAssign => BinaryOp::Div,
                    AssignOp::RemAssign => BinaryOp::Rem,
                    AssignOp::Assign => unreachable!(),
                };
                let result = self.compile_binary_values(old, value, binary, item.span)?;
                self.builder
                    .build_store(pointer, result.basic())
                    .expect("store compound assignment");
                Ok(())
            }
        }
    }

    /// Resolve an assignment target to the address of its storage.
    fn place_pointer(&mut self, target: &Expr) -> GResult<(PointerValue<'ctx>, Ty)> {
        match &target.kind {
            ExprKind::Path(path) => {
                if path.segments.len() != 1 {
                    return unsupported("assignment through paths", target.span);
                }
                let name = &path.segments[0].name;
                let Some(slot) = self.lookup_var(name) else {
                    return error_at("E3001", format!("undefined name `{name}`"), target.span);
                };
                if !slot.mutable {
                    return error_at(
                        "E5002",
                        format!("cannot assign to immutable binding `{name}`"),
                        target.span,
                    );
                }
                Ok((slot.ptr, slot.ty))
            }
            ExprKind::Field { receiver, field } => {
                let base_ty = self.auto_deref_ty(&self.ty_of(receiver)?);
                let inst = self.struct_inst(&base_ty)?;
                let index = inst
                    .fields
                    .iter()
                    .position(|item| item.name == field.name)
                    .ok_or_else(|| {
                        Diagnostic::error(
                            "E4005",
                            format!("struct has no field `{}`", field.name),
                            field.span,
                        )
                    })?;
                let object = self.object_pointer(receiver)?;
                let struct_ty = self.struct_llvm_ty(&base_ty, &inst);
                let pointer = self
                    .builder
                    .build_struct_gep(struct_ty, object, index as u32, "field.assign")
                    .expect("field address");
                Ok((pointer, inst.fields[index].ty.clone()))
            }
            ExprKind::Index {
                target: array,
                index,
            } => {
                let array_ty = self.auto_deref_ty(&self.ty_of(array)?);
                let elem_ty = match &array_ty {
                    Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
                    other => {
                        return error_at(
                            "E4001",
                            format!("cannot index into `{other}`"),
                            array.span,
                        )
                    }
                };
                let object = self.compile_expr(array, None)?.pointer();
                self.ensure_array_unique(object, &elem_ty);
                let element = self.array_element_pointer(object, &array_ty, index)?;
                Ok((element, elem_ty))
            }
            _ => unsupported("assignment to this target", target.span),
        }
    }

    fn compile_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        else_branch: Option<&crate::ast::ElseBranch>,
        span: Span,
    ) -> GResult<()> {
        let condition = self.compile_expr(cond, Some(&Ty::Bool))?;
        if condition.ty != Ty::Bool {
            return error_at("E4001", "`if` condition must be Bool", cond.span);
        }
        let condition = condition.int_value();

        let then_bb = self.append_block("if.then");
        let else_bb = self.append_block("if.else");
        let merge_bb = self.append_block("if.end");
        self.builder
            .build_conditional_branch(condition, then_bb, else_bb)
            .expect("branch on if condition");

        self.builder.position_at_end(then_bb);
        self.compile_block(then_block)?;
        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(merge_bb)
                .expect("branch to merge");
        }

        self.builder.position_at_end(else_bb);
        if let Some(branch) = else_branch {
            match branch {
                crate::ast::ElseBranch::ElseIf(nested) => {
                    let stmt = Stmt::If((**nested).clone());
                    self.compile_stmt(&stmt)?;
                }
                crate::ast::ElseBranch::Else(block) => {
                    self.compile_block(block)?;
                }
            }
        }
        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(merge_bb)
                .expect("branch to merge");
        }

        self.builder.position_at_end(merge_bb);
        let _ = span;
        Ok(())
    }

    fn compile_while(&mut self, cond: &Expr, body: &Block, span: Span) -> GResult<()> {
        let cond_bb = self.append_block("while.cond");
        let body_bb = self.append_block("while.body");
        let exit_bb = self.append_block("while.end");
        self.builder
            .build_unconditional_branch(cond_bb)
            .expect("branch to while condition");

        self.builder.position_at_end(cond_bb);
        let condition = self.compile_expr(cond, Some(&Ty::Bool))?;
        if condition.ty != Ty::Bool {
            return error_at("E4001", "`while` condition must be Bool", cond.span);
        }
        self.builder
            .build_conditional_branch(condition.int_value(), body_bb, exit_bb)
            .expect("branch on while condition");

        self.builder.position_at_end(body_bb);
        self.loops.push(LoopInfo {
            break_bb: exit_bb,
            continue_bb: cond_bb,
            scope_depth: self.scopes.len(),
        });
        self.compile_block(body)?;
        self.loops.pop();
        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(cond_bb)
                .expect("branch back to while condition");
        }

        self.builder.position_at_end(exit_bb);
        let _ = span;
        Ok(())
    }

    fn compile_for(&mut self, item: &ForStmt) -> GResult<()> {
        if let Some(end) = &item.range_end {
            return self.compile_range_for(item, end);
        }

        let array_ty = self.auto_deref_ty(&self.ty_of(&item.iter)?);
        let elem_ty = match &array_ty {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            other => {
                return error_at(
                    "E4001",
                    format!("`for ... in` requires an array, found `{other}`"),
                    item.iter.span,
                )
            }
        };
        let array = self.compile_expr(&item.iter, Some(&array_ty))?;
        // Iterate a snapshot object sharing the original buffer. Mutating the
        // source array inside the body (push/reassign) must not replace or
        // free the buffer under the iterator.
        let elem_size = self.value_size_align(&elem_ty).0.max(1);
        let object = self
            .call_runtime_value(
                "tess_array_clone",
                &[
                    array.pointer().into(),
                    self.context.i64_type().const_int(elem_size, false).into(),
                ],
            )
            .expect("clone loop array")
            .into_pointer_value();
        let array_struct = self.array_llvm_ty();
        let i64_ty = self.context.i64_type();
        let len = self
            .builder
            .build_load(
                i64_ty,
                self.builder
                    .build_struct_gep(array_struct, object, 0, "for.len")
                    .expect("array len field"),
                "for.len",
            )
            .expect("load array len")
            .into_int_value();
        let data = self
            .builder
            .build_load(
                self.ptr_type(),
                self.builder
                    .build_struct_gep(array_struct, object, 1, "for.data")
                    .expect("array data field"),
                "for.data",
            )
            .expect("load array data")
            .into_pointer_value();

        let index_alloca = self.entry_alloca(&Ty::int_default(), "for.index");
        self.builder
            .build_store(index_alloca, i64_ty.const_zero())
            .expect("init for index");

        let cond_bb = self.append_block("for.cond");
        let body_bb = self.append_block("for.body");
        let inc_bb = self.append_block("for.inc");
        let exit_bb = self.append_block("for.end");
        self.builder
            .build_unconditional_branch(cond_bb)
            .expect("branch to for cond");

        self.builder.position_at_end(cond_bb);
        let index = self
            .builder
            .build_load(i64_ty, index_alloca, "for.index")
            .expect("load for index")
            .into_int_value();
        let more = self
            .builder
            .build_int_compare(IntPredicate::SLT, index, len, "for.more")
            .expect("compare for index");
        self.builder
            .build_conditional_branch(more, body_bb, exit_bb)
            .expect("branch on for condition");

        self.builder.position_at_end(body_bb);
        let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
        let element_ptr = unsafe {
            self.builder
                .build_gep(elem_llvm, data, &[index], "for.element")
        }
        .expect("array element address");
        let loaded = self
            .builder
            .build_load(elem_llvm, element_ptr, "for.element")
            .expect("load array element");
        let value = self.materialize_load(&elem_ty, loaded)?;
        let value = self.ensure_owned(value);
        let alloca = self.entry_alloca(&elem_ty, &format!("for.{}", item.var.name));
        self.builder
            .build_store(alloca, value.basic())
            .expect("store for variable");

        let scope_depth = self.scopes.len();
        self.scopes.push(Scope::default());
        self.scopes.last_mut().expect("scope").vars.insert(
            item.var.name.clone(),
            VarSlot {
                ty: elem_ty.clone(),
                ptr: alloca,
                mutable: false,
            },
        );
        self.loops.push(LoopInfo {
            break_bb: exit_bb,
            continue_bb: inc_bb,
            scope_depth,
        });
        self.compile_block(&item.body)?;
        self.loops.pop();
        if !self.is_terminated() {
            self.emit_release_scope(scope_depth);
        }
        self.scopes.pop();
        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(inc_bb)
                .expect("branch to for increment");
        }

        self.builder.position_at_end(inc_bb);
        let index = self
            .builder
            .build_load(i64_ty, index_alloca, "for.index")
            .expect("load for index")
            .into_int_value();
        let next = self
            .builder
            .build_int_add(index, i64_ty.const_int(1, false), "for.next")
            .expect("increment for index");
        self.builder
            .build_store(index_alloca, next)
            .expect("store for index");
        self.builder
            .build_unconditional_branch(cond_bb)
            .expect("branch back to for cond");

        self.builder.position_at_end(exit_bb);
        self.call_runtime_void("tess_array_release_temp", &[object.into()]);
        Ok(())
    }

    fn compile_range_for(&mut self, item: &ForStmt, end: &Expr) -> GResult<()> {
        let i64_ty = self.context.i64_type();
        let start = self.compile_expr(&item.iter, Some(&Ty::int_default()))?;
        let end_value = self.compile_expr(end, Some(&Ty::int_default()))?;
        let start = self.coerce(start, &Ty::int_default(), item.iter.span)?;
        let end_value = self.coerce(end_value, &Ty::int_default(), end.span)?;

        let index_alloca = self.entry_alloca(&Ty::int_default(), "range.index");
        self.builder
            .build_store(index_alloca, start.basic())
            .expect("init range index");
        let end_alloca = self.entry_alloca(&Ty::int_default(), "range.end");
        self.builder
            .build_store(end_alloca, end_value.basic())
            .expect("init range end");

        let cond_bb = self.append_block("range.cond");
        let body_bb = self.append_block("range.body");
        let inc_bb = self.append_block("range.inc");
        let exit_bb = self.append_block("range.end");
        self.builder
            .build_unconditional_branch(cond_bb)
            .expect("branch to range cond");

        self.builder.position_at_end(cond_bb);
        let index = self
            .builder
            .build_load(i64_ty, index_alloca, "range.index")
            .expect("load range index")
            .into_int_value();
        let limit = self
            .builder
            .build_load(i64_ty, end_alloca, "range.end")
            .expect("load range end")
            .into_int_value();
        let more = self
            .builder
            .build_int_compare(IntPredicate::SLT, index, limit, "range.more")
            .expect("compare range index");
        self.builder
            .build_conditional_branch(more, body_bb, exit_bb)
            .expect("branch on range condition");

        self.builder.position_at_end(body_bb);
        let alloca = self.entry_alloca(&Ty::int_default(), &format!("range.{}", item.var.name));
        self.builder
            .build_store(alloca, index)
            .expect("store range variable");
        let scope_depth = self.scopes.len();
        self.scopes.push(Scope::default());
        self.scopes.last_mut().expect("scope").vars.insert(
            item.var.name.clone(),
            VarSlot {
                ty: Ty::int_default(),
                ptr: alloca,
                mutable: false,
            },
        );
        self.loops.push(LoopInfo {
            break_bb: exit_bb,
            continue_bb: inc_bb,
            scope_depth,
        });
        self.compile_block(&item.body)?;
        self.loops.pop();
        self.scopes.pop();
        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(inc_bb)
                .expect("branch to range increment");
        }

        self.builder.position_at_end(inc_bb);
        let index = self
            .builder
            .build_load(i64_ty, index_alloca, "range.index")
            .expect("load range index")
            .into_int_value();
        let next = self
            .builder
            .build_int_add(index, i64_ty.const_int(1, false), "range.next")
            .expect("increment range index");
        self.builder
            .build_store(index_alloca, next)
            .expect("store range index");
        self.builder
            .build_unconditional_branch(cond_bb)
            .expect("branch back to range cond");

        self.builder.position_at_end(exit_bb);
        Ok(())
    }

    fn compile_match(&mut self, item: &MatchStmt) -> GResult<()> {
        let scrutinee_ty = self.ty_of(&item.scrutinee)?;
        let scrutinee = self.compile_expr(&item.scrutinee, Some(&scrutinee_ty))?;
        let scrutinee = self.materialize_load(&scrutinee_ty, scrutinee.val.expect("scrutinee"))?;
        let end_bb = self.append_block("match.end");

        for arm in &item.arms {
            let plan = match &arm.pattern {
                Some(pattern) => self.pattern_plan(pattern, &scrutinee_ty)?,
                None => PatternPlan::default(),
            };
            let body_bb = self.append_block("match.arm");
            let next_bb = self.append_block("match.next");

            self.emit_pattern_conditions(
                &plan.conditions,
                &scrutinee,
                &scrutinee_ty,
                body_bb,
                next_bb,
            )?;

            self.builder.position_at_end(body_bb);
            self.scopes.push(Scope::default());
            self.bind_pattern_values(&plan.bindings, &scrutinee, &scrutinee_ty)?;
            self.compile_block(&arm.body)?;
            let depth = self.scopes.len() - 1;
            if !self.is_terminated() {
                self.emit_release_scope(depth);
            }
            self.scopes.pop();
            if !self.is_terminated() {
                self.builder
                    .build_unconditional_branch(end_bb)
                    .expect("branch to match end");
            }

            self.builder.position_at_end(next_bb);
        }

        if !self.is_terminated() {
            self.builder
                .build_unconditional_branch(end_bb)
                .expect("branch to match end");
        }
        self.builder.position_at_end(end_bb);
        Ok(())
    }

    fn emit_pattern_conditions(
        &mut self,
        conditions: &[PatternCondition],
        scrutinee: &CValue<'ctx>,
        scrutinee_ty: &Ty,
        body_bb: inkwell::basic_block::BasicBlock<'ctx>,
        fail_bb: inkwell::basic_block::BasicBlock<'ctx>,
    ) -> GResult<()> {
        if conditions.is_empty() {
            self.builder
                .build_unconditional_branch(body_bb)
                .expect("pattern match");
            return Ok(());
        }

        for condition in conditions {
            let ok_bb = self.append_block("pattern.ok");
            match condition {
                PatternCondition::Tag { path, tag } => {
                    let value = self.resolve_path(scrutinee, scrutinee_ty, path)?;
                    let current = self.enum_tag(value.pointer(), &value.ty, "pattern.tag")?;
                    let expected = self.context.i64_type().const_int(*tag as u64, false);
                    let equal = self
                        .builder
                        .build_int_compare(IntPredicate::EQ, current, expected, "pattern.tag.eq")
                        .expect("tag compare");
                    self.builder
                        .build_conditional_branch(equal, ok_bb, fail_bb)
                        .expect("branch on tag pattern");
                }
                PatternCondition::Literal { path, lit } => {
                    let value = self.resolve_path(scrutinee, scrutinee_ty, path)?;
                    let literal = self.compile_expr(lit, Some(&value.ty))?;
                    let equal = self.values_equal(&value, &literal, lit.span)?;
                    self.release_temp(literal);
                    self.builder
                        .build_conditional_branch(equal, ok_bb, fail_bb)
                        .expect("branch on literal pattern");
                }
            }
            self.builder.position_at_end(ok_bb);
        }

        self.builder
            .build_unconditional_branch(body_bb)
            .expect("pattern match");
        Ok(())
    }

    fn bind_pattern_values(
        &mut self,
        bindings: &[PatternBinding],
        scrutinee: &CValue<'ctx>,
        scrutinee_ty: &Ty,
    ) -> GResult<()> {
        for binding in bindings {
            let value = self.resolve_path(scrutinee, scrutinee_ty, &binding.path)?;
            let value = self.ensure_owned(value);
            let alloca = self.entry_alloca(&binding.ty, &format!("pattern.{}", binding.name));
            self.builder
                .build_store(alloca, value.basic())
                .expect("store pattern binding");
            self.scopes.last_mut().expect("scope").vars.insert(
                binding.name.clone(),
                VarSlot {
                    ty: binding.ty.clone(),
                    ptr: alloca,
                    mutable: false,
                },
            );
        }
        Ok(())
    }

    fn pattern_plan(&self, pattern: &Pattern, ty: &Ty) -> GResult<PatternPlan> {
        let mut plan = PatternPlan::default();
        self.pattern_plan_into(pattern, ty, &mut Vec::new(), &mut plan)?;
        Ok(plan)
    }

    fn pattern_plan_into(
        &self,
        pattern: &Pattern,
        ty: &Ty,
        path: &mut Vec<(usize, usize)>,
        plan: &mut PatternPlan,
    ) -> GResult<()> {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Error => Ok(()),
            PatternKind::None => {
                if !matches!(ty, Ty::Option(_)) {
                    return error_at("E4001", "`none` pattern requires an Option", pattern.span);
                }
                plan.conditions.push(PatternCondition::Tag {
                    path: path.clone(),
                    tag: 1,
                });
                Ok(())
            }
            PatternKind::Literal(lit) => {
                plan.conditions.push(PatternCondition::Literal {
                    path: path.clone(),
                    lit: Box::new(lit.clone()),
                });
                Ok(())
            }
            PatternKind::Variant { name, args } => {
                let Some((tag, fields)) = self.variant_lookup(ty, &name.name) else {
                    if args.is_none() {
                        plan.bindings.push(PatternBinding {
                            name: name.name.clone(),
                            ty: ty.clone(),
                            path: path.clone(),
                        });
                        return Ok(());
                    }
                    return error_at(
                        "E3001",
                        format!("type `{ty}` has no variant `{}`", name.name),
                        pattern.span,
                    );
                };
                plan.conditions.push(PatternCondition::Tag {
                    path: path.clone(),
                    tag,
                });
                let patterns = args.as_deref().unwrap_or(&[]);
                for (index, (sub_pattern, field_ty)) in
                    patterns.iter().zip(fields.iter()).enumerate()
                {
                    path.push((tag, index));
                    self.pattern_plan_into(sub_pattern, field_ty, path, plan)?;
                    path.pop();
                }
                Ok(())
            }
        }
    }

    fn compile_return(&mut self, value: Option<&Expr>, span: Span) -> GResult<()> {
        let result = match value {
            Some(expr) if self.fn_ret != Ty::Unit => {
                let ret = self.fn_ret.clone();
                let value = self.compile_expr(expr, Some(&ret))?;
                let value = self.coerce(value, &ret, expr.span)?;
                let value = self.ensure_owned(value);
                Some(value.basic())
            }
            Some(_) => None,
            None => None,
        };

        self.emit_debug_location(span);
        self.emit_release_all_scopes();
        self.emit_frame_pop();
        match result {
            Some(value) => self
                .builder
                .build_return(Some(&value))
                .expect("return value"),
            None => self.builder.build_return(None).expect("return"),
        };
        Ok(())
    }

    fn compile_jump(&mut self, is_break: bool, span: Span) -> GResult<()> {
        let Some(info) = self.loops.last().copied() else {
            return error_at("E3006", "`break`/`continue` outside of a loop", span);
        };
        self.emit_release_scopes_above(info.scope_depth);
        let target = if is_break {
            info.break_bb
        } else {
            info.continue_bb
        };
        self.builder
            .build_unconditional_branch(target)
            .expect("loop jump");
        Ok(())
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    fn compile_expr(&mut self, expr: &Expr, hint: Option<&Ty>) -> GResult<CValue<'ctx>> {
        match &expr.kind {
            ExprKind::Int(raw) => self.compile_int_literal(raw, hint, expr.span),
            ExprKind::Float(raw) => self.compile_float_literal(raw, hint, expr),
            ExprKind::Str(text) => Ok(self.emit_string_literal(text)),
            ExprKind::Char(value) => Ok(CValue::char(
                self.context.i32_type().const_int(*value as u64, false),
            )),
            ExprKind::Bool(value) => {
                let raw = if *value { 1 } else { 0 };
                let value = self.context.bool_type().const_int(raw, false);
                Ok(CValue::boolean(value))
            }
            ExprKind::Unit => Ok(CValue::unit()),
            ExprKind::None => self.compile_none_literal(expr),
            ExprKind::SelfExpr => self.compile_self(expr),
            ExprKind::Path(path) => self.compile_path(path, expr),
            ExprKind::Call { callee, args } => self.compile_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.compile_method_call(receiver, &method.name, args, expr.span),
            ExprKind::Field { receiver, field } => {
                self.compile_field(receiver, &field.name, field.span)
            }
            ExprKind::Index { target, index } => self.compile_index(target, index, expr.span),
            ExprKind::Unary { op, operand } => self.compile_unary(*op, operand, expr.span, hint),
            ExprKind::Binary { left, op, right } => {
                self.compile_binary(left, *op, right, expr.span)
            }
            ExprKind::Cast {
                expr: inner,
                ty,
                unchecked,
            } => self.compile_cast(inner, ty, *unchecked, expr.span),
            ExprKind::Try(inner) => self.compile_try(inner, expr.span),
            ExprKind::Array(elems) => self.compile_array(elems, expr),
            ExprKind::ArrayRepeat { elem, len } => self.compile_array_repeat(elem, len, expr),
            ExprKind::StructLiteral { ty, fields } => self.compile_struct_literal(ty, fields, expr),
            ExprKind::Lambda { params, body, .. } => self.compile_lambda(params, body, expr.span),
            ExprKind::Paren(inner) => self.compile_expr(inner, hint),
            ExprKind::UnsafeBlock(block) => {
                self.compile_block(block)?;
                Ok(CValue::unit())
            }
            ExprKind::Error => unsupported("erroneous expressions", expr.span),
        }
    }

    fn compile_self(&mut self, expr: &Expr) -> GResult<CValue<'ctx>> {
        let Some(slot) = self.lookup_var("self") else {
            if self.is_lambda_capture("self") {
                return unsupported("lambdas that capture outer variables", expr.span);
            }
            return error_at("E3001", "`self` is not available here", expr.span);
        };
        let loaded = self
            .builder
            .build_load(self.llvm_value_type_or_i8(&slot.ty), slot.ptr, "self")
            .expect("load self");
        self.materialize_load(&slot.ty, loaded)
    }

    fn compile_int_literal(
        &mut self,
        raw: &str,
        hint: Option<&Ty>,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let (value, suffix) = parse_int_literal(raw).ok_or_else(|| {
            Diagnostic::error("E1004", format!("invalid integer literal `{raw}`"), span)
        })?;
        let ty = match suffix {
            Some(ty) => ty,
            None => match hint {
                Some(Ty::Int(ty)) => *ty,
                _ => IntTy::I64,
            },
        };
        let (min, max) = int_bounds(ty);
        if value < min || value > max {
            return error_at(
                "E1004",
                format!(
                    "integer literal `{raw}` is out of range for `{}`",
                    ty.name()
                ),
                span,
            );
        }
        let int_ty = self.int_type(ty);
        Ok(CValue::int(ty, int_ty.const_int(value as u64, false)))
    }

    fn compile_float_literal(
        &mut self,
        raw: &str,
        hint: Option<&Ty>,
        expr: &Expr,
    ) -> GResult<CValue<'ctx>> {
        let (value, suffix) = parse_float_literal(raw).ok_or_else(|| {
            Diagnostic::error(
                "E1004",
                format!("invalid floating-point literal `{raw}`"),
                expr.span,
            )
        })?;
        let ty = match suffix {
            Some(ty) => ty,
            None => match hint {
                Some(Ty::Float(ty)) => *ty,
                _ => match self.ty_of(expr) {
                    Ok(Ty::Float(ty)) => ty,
                    _ => FloatTy::F64,
                },
            },
        };
        match ty {
            FloatTy::F32 => Ok(CValue::float(
                ty,
                self.context.f32_type().const_float(value),
            )),
            FloatTy::F64 => Ok(CValue::float(
                ty,
                self.context.f64_type().const_float(value),
            )),
        }
    }

    fn compile_none_literal(&mut self, expr: &Expr) -> GResult<CValue<'ctx>> {
        let ty = self.ty_of(expr)?;
        match &ty {
            Ty::Option(_) => self.construct_variant_value(&ty, 1, &[]),
            other => error_at(
                "E4001",
                format!("`none` requires Option, found `{other}`"),
                expr.span,
            ),
        }
    }

    fn compile_path(&mut self, path: &crate::ast::Path, expr: &Expr) -> GResult<CValue<'ctx>> {
        if path.segments.len() == 1 {
            let name = &path.segments[0].name;
            if let Some(slot) = self.lookup_var(name) {
                let loaded = self
                    .builder
                    .build_load(self.llvm_value_type_or_i8(&slot.ty), slot.ptr, name)
                    .expect("load local");
                return self.materialize_load(&slot.ty, loaded);
            }
            if let Some(constant) = self.consts.get(name).copied() {
                let ty = self.ty_of(expr)?;
                return self.compile_expr(&constant.value, Some(&ty));
            }
            return self.capture_error(name, path.span);
        }

        if path.segments.len() == 2 {
            let type_name = &path.segments[0].name;
            if self.enums.contains_key(type_name) {
                let ty = self.ty_of(expr)?;
                let variant = &path.segments[1].name;
                let Some((tag, _)) = self.variant_lookup(&ty, variant) else {
                    return error_at(
                        "E3001",
                        format!("enum `{type_name}` has no variant `{variant}`"),
                        path.span,
                    );
                };
                return self.construct_variant_value(&ty, tag, &[]);
            }
        }

        unsupported("module paths", path.span)
    }

    fn compile_call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let ExprKind::Path(path) = &callee.kind else {
            let value = self.compile_expr(callee, None)?;
            return self.call_fn_pointer(value, args, span);
        };
        let segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.name.clone())
            .collect();

        if segments.len() == 1 {
            let name = segments[0].as_str();
            match name {
                "print" | "eprint" | "eprintln" => return self.compile_print(name, args, span),
                "format" => return self.compile_format(args, span),
                "panic" => return self.compile_panic(args, span),
                "assert" => return self.compile_assert(args, span),
                "some" => {
                    let ty = self.ty_of_span(span)?;
                    let inner = match &ty {
                        Ty::Option(inner) => (**inner).clone(),
                        _ => Ty::Error,
                    };
                    let value = self.compile_expr(&args[0], Some(&inner))?;
                    let value = self.coerce(value, &inner, args[0].span)?;
                    return self.construct_variant_value(&ty.clone(), 0, &[value]);
                }
                "ok" | "err" => {
                    let ty = self.ty_of_span(span)?;
                    let inner = match (&ty, name) {
                        (Ty::Result(ok, _), "ok") => (**ok).clone(),
                        (Ty::Result(_, err), _) => (**err).clone(),
                        _ => Ty::Error,
                    };
                    let value = self.compile_expr(&args[0], Some(&inner))?;
                    let value = self.coerce(value, &inner, args[0].span)?;
                    let tag = if name == "ok" { 0 } else { 1 };
                    return self.construct_variant_value(&ty.clone(), tag, &[value]);
                }
                _ => {}
            }

            if let Some(slot) = self.lookup_var(name) {
                let ty = subst_ty(&slot.ty, &self.subst);
                if matches!(ty, Ty::Fn(_, _)) {
                    let value = self.compile_expr(callee, None)?;
                    return self.call_fn_pointer(value, args, span);
                }
            }
            if self.is_lambda_capture(name) {
                return unsupported("lambdas that capture outer variables", span);
            }
            let Some(function) = self.functions_decl.get(name).copied() else {
                return error_at("E3001", format!("undefined function `{name}`"), span);
            };
            let subst = self.infer_call_subst(function, args)?;
            let fn_value = self.ensure_function(function, &subst)?;
            return self.call_function(fn_value, function, &subst, args, span);
        }

        if let Some(module) = self.imports.get(&segments[0]).cloned() {
            let full = format!("{module}::{}", segments[1..].join("::"));
            return self.compile_std_call(&full, args, span);
        }

        let joined = segments.join("::");
        if joined.starts_with("std::") {
            return self.compile_std_call(&joined, args, span);
        }

        if let Some(enum_decl) = self.enums.get(&segments[0]).copied() {
            if segments.len() == 2 {
                let ty = self.ty_of_span(span)?;
                let variant = &segments[1];
                let Some((tag, fields)) = self.variant_lookup(&ty, variant) else {
                    return error_at(
                        "E3001",
                        format!("enum `{}` has no variant `{variant}`", enum_decl.name.name),
                        span,
                    );
                };
                let mut values = Vec::new();
                for (arg, field_ty) in args.iter().zip(fields.iter()) {
                    let value = self.compile_expr(arg, Some(field_ty))?;
                    let value = self.coerce(value, field_ty, arg.span)?;
                    values.push(self.ensure_owned(value));
                }
                return self.construct_variant_value(&ty, tag, &values);
            }
        }

        if segments[0] == "Error" && segments[1] == "new" {
            let message = self.compile_expr(&args[0], Some(&Ty::String))?;
            let message = self.coerce(message, &Ty::String, args[0].span)?;
            return self.construct_error(0, message);
        }

        if let Some(method) = self.find_assoc_method(&segments[0], &segments[1]) {
            let self_ty = self.named_type(&segments[0]);
            let subst = self.infer_method_subst(&method, &self_ty, args, true)?;
            let fn_value = self.ensure_method_function(&method, &subst, &self_ty)?;
            return self
                .call_method_function(fn_value, &method, &subst, &self_ty, None, args, span);
        }

        unsupported("this call target", span)
    }

    fn infer_call_subst(&self, function: &FnDecl, args: &[Expr]) -> GResult<HashMap<String, Ty>> {
        let generics = generics_of(function.generics.as_ref());
        if generics.is_empty() {
            return Ok(HashMap::new());
        }
        let mut map = HashMap::new();
        let generic_set: HashSet<String> = generics.iter().cloned().collect();
        for (param, arg) in function.params.iter().zip(args.iter()) {
            if let Some(ty) = &param.ty {
                let actual = self.ty_of(arg)?;
                self.unify_decl_type(ty, &actual, &generic_set, &mut map);
            }
        }
        Ok(map)
    }

    fn call_function(
        &mut self,
        fn_value: FunctionValue<'ctx>,
        function: &FnDecl,
        subst: &HashMap<String, Ty>,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let saved = subst.clone();
        let params: Vec<Ty> = function
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => self.resolve_type_with(ty, &saved, None),
                None => Ok(Ty::Error),
            })
            .collect::<GResult<Vec<_>>>()?;
        if params.len() != args.len() {
            return error_at(
                "E4002",
                format!(
                    "`{}` expects {} argument(s), found {}",
                    function.name.name,
                    params.len(),
                    args.len()
                ),
                span,
            );
        }

        let mut values = Vec::with_capacity(args.len());
        for (arg, expected) in args.iter().zip(params.iter()) {
            let value = self.compile_expr(arg, Some(expected))?;
            let value = self.coerce(value, expected, arg.span)?;
            values.push(self.ensure_owned(value));
        }

        let meta: Vec<BasicMetadataValueEnum<'ctx>> =
            values.iter().map(|value| value.basic().into()).collect();
        let call = self
            .builder
            .build_call(fn_value, &meta, "call")
            .expect("build function call");

        for value in values {
            self.release_call_arg(value);
        }

        let ret = self.resolve_type_with(&function.ret, &saved, None)?;
        self.call_result(call, &ret)
    }

    /// Call a `Ty::Fn` value (local binding, parameter, lambda or returned
    /// function) through its function pointer.
    fn call_fn_pointer(
        &mut self,
        callee: CValue<'ctx>,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let ty = subst_ty(&callee.ty, &self.subst);
        let Ty::Fn(params, ret) = ty else {
            return error_at("E4009", "expression is not callable", span);
        };
        if params.len() != args.len() {
            return error_at(
                "E4002",
                format!(
                    "function value expects {} argument(s), found {}",
                    params.len(),
                    args.len()
                ),
                span,
            );
        }

        let mut values = Vec::with_capacity(args.len());
        for (arg, expected) in args.iter().zip(params.iter()) {
            let value = self.compile_expr(arg, Some(expected))?;
            let value = self.coerce(value, expected, arg.span)?;
            values.push(self.ensure_owned(value));
        }

        let fn_ty = self.function_type(&params, &ret);
        let meta: Vec<BasicMetadataValueEnum<'ctx>> =
            values.iter().map(|value| value.basic().into()).collect();
        let call = self
            .builder
            .build_indirect_call(fn_ty, callee.pointer(), &meta, "indirect")
            .expect("build indirect call");

        for value in values {
            self.release_call_arg(value);
        }

        self.call_result(call, &ret)
    }

    fn call_result(
        &mut self,
        call: inkwell::values::CallSiteValue<'ctx>,
        ret: &Ty,
    ) -> GResult<CValue<'ctx>> {
        match call.try_as_basic_value() {
            ValueKind::Basic(value) => match ret {
                Ty::String => Ok(CValue::string(value.into_pointer_value(), true)),
                Ty::Bool => Ok(CValue::boolean(value.into_int_value())),
                Ty::Int(ty) => Ok(CValue::int(*ty, value.into_int_value())),
                Ty::Unit => Ok(CValue::unit()),
                Ty::Fn(_, _) => Ok(CValue::raw(ret.clone(), value)),
                _ => Ok(CValue::owned_composite(
                    ret.clone(),
                    value.into_pointer_value(),
                )),
            },
            ValueKind::Instruction(_) => Ok(CValue::unit()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call_method_function(
        &mut self,
        fn_value: FunctionValue<'ctx>,
        method: &MethodRef<'p>,
        subst: &HashMap<String, Ty>,
        self_ty: &Ty,
        receiver: Option<&Expr>,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let mut saved = subst.clone();
        saved.insert("Self".to_string(), self_ty.clone());
        let params: Vec<Ty> = method
            .decl
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => self.resolve_type_with(ty, &saved, Some(self_ty)),
                None => Ok(self_ty.clone()),
            })
            .collect::<GResult<Vec<_>>>()?;

        let self_offset = if method
            .decl
            .params
            .first()
            .is_some_and(|param| param.name.name == "self")
        {
            1
        } else {
            0
        };
        let expected_args = params.len().saturating_sub(self_offset);
        if expected_args != args.len() {
            return error_at(
                "E4002",
                format!(
                    "method `{}` expects {} argument(s), found {}",
                    method.decl.name.name,
                    expected_args,
                    args.len()
                ),
                span,
            );
        }

        let mut values = Vec::with_capacity(params.len());
        if self_offset == 1 {
            let receiver = receiver.expect("method receiver");
            let self_ty_param = &params[0];
            let value = self.receiver_value(receiver, self_ty_param)?;
            values.push(value);
        }
        for (arg, expected) in args.iter().zip(params.iter().skip(self_offset)) {
            let value = self.compile_expr(arg, Some(expected))?;
            let value = self.coerce(value, expected, arg.span)?;
            values.push(self.ensure_owned(value));
        }

        let meta: Vec<BasicMetadataValueEnum<'ctx>> =
            values.iter().map(|value| value.basic().into()).collect();
        let call = self
            .builder
            .build_call(fn_value, &meta, "method")
            .expect("build method call");
        for value in values {
            self.release_call_arg(value);
        }
        let ret = self.resolve_type_with(&method.decl.ret, &saved, Some(self_ty))?;
        self.call_result(call, &ret)
    }

    fn receiver_value(&mut self, receiver: &Expr, param_ty: &Ty) -> GResult<CValue<'ctx>> {
        match param_ty {
            Ty::Ref { inner, .. } => {
                if is_composite(inner) {
                    self.compile_expr(receiver, None)
                } else {
                    let value = self.compile_expr(receiver, Some(inner))?;
                    let alloca = self.entry_alloca(inner, "ref.arg");
                    self.builder
                        .build_store(alloca, value.basic())
                        .expect("store reference argument");
                    Ok(CValue::raw(param_ty.clone(), alloca.into()))
                }
            }
            _ => {
                let value = self.compile_expr(receiver, Some(param_ty))?;
                let value = self.coerce(value, param_ty, receiver.span)?;
                Ok(self.ensure_owned(value))
            }
        }
    }

    fn compile_print(&mut self, name: &str, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.len() != 1 {
            return error_at("E4002", format!("`{name}` expects 1 argument"), span);
        }
        let value = self.compile_expr(&args[0], Some(&Ty::String))?;
        if value.ty != Ty::String {
            return error_at("E4001", "`print` expects a String", args[0].span);
        }
        let value = self.ensure_owned(value);
        let runtime = match name {
            "print" => "tess_print",
            "eprint" => "tess_eprint",
            _ => "tess_eprintln",
        };
        self.call_runtime_void(runtime, &[value.basic()]);
        self.release_temp(value);
        Ok(CValue::unit())
    }

    fn compile_format(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.is_empty() {
            return error_at("E4002", "`format` expects a format string", span);
        }
        let ExprKind::Str(template) = &args[0].kind else {
            return error_at(
                "E4008",
                "`format` requires a string literal template",
                args[0].span,
            );
        };

        let parts = parse_format_template(template);
        let holes = parts
            .iter()
            .filter(|part| matches!(part, FormatPart::Hole))
            .count();
        if holes != args.len() - 1 {
            return error_at(
                "E4002",
                format!(
                    "format template has {holes} placeholder(s), but {} value(s) were provided",
                    args.len() - 1
                ),
                span,
            );
        }

        let mut result: Option<CValue<'ctx>> = None;
        let mut hole_index = 1usize;
        for part in parts {
            let piece = match part {
                FormatPart::Text(text) => self.emit_string_literal(&text),
                FormatPart::Hole => {
                    let argument = &args[hole_index];
                    hole_index += 1;
                    self.format_argument(argument)?
                }
            };

            result = match result {
                None => Some(piece),
                Some(previous) => {
                    let concatenated = self
                        .call_runtime_value("tess_str_concat", &[previous.basic(), piece.basic()])
                        .expect("concat returns a string");
                    self.release_temp(previous);
                    self.release_temp(piece);
                    Some(CValue::string(concatenated.into_pointer_value(), true))
                }
            };
        }

        Ok(result.unwrap_or_else(|| self.emit_string_literal("")))
    }

    fn format_argument(&mut self, argument: &Expr) -> GResult<CValue<'ctx>> {
        let value = self.compile_expr(argument, None)?;
        match value.ty {
            Ty::String => Ok(value),
            Ty::Int(ty) => {
                let value = self.coerce(value, &Ty::Int(IntTy::I64), argument.span)?;
                let _ = ty;
                let string = self
                    .call_runtime_value("tess_i64_to_str", &[value.basic()])
                    .expect("int to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            Ty::Bool => {
                let widened = self
                    .builder
                    .build_int_z_extend(value.int_value(), self.context.i32_type(), "bool.i32")
                    .expect("widen bool");
                let string = self
                    .call_runtime_value("tess_bool_to_str", &[widened.into()])
                    .expect("bool to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            Ty::Float(FloatTy::F32) => {
                let string = self
                    .call_runtime_value("tess_f32_to_str", &[value.float_value().into()])
                    .expect("float to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            Ty::Float(FloatTy::F64) => {
                let string = self
                    .call_runtime_value("tess_f64_to_str", &[value.float_value().into()])
                    .expect("float to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            Ty::Char => {
                let string = self
                    .call_runtime_value("tess_char_to_str", &[value.int_value().into()])
                    .expect("char to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            _ => error_at("E4001", "cannot format this value", argument.span),
        }
    }

    fn compile_panic(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.len() != 1 {
            return error_at("E4002", "`panic` expects 1 argument", span);
        }
        let value = self.compile_expr(&args[0], Some(&Ty::String))?;
        if value.ty != Ty::String {
            return error_at("E4001", "`panic` expects a String", args[0].span);
        }
        let value = self.ensure_owned(value);
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic", &[value.basic()]);
        self.builder
            .build_unreachable()
            .expect("unreachable after panic");
        Ok(CValue::unit())
    }

    fn compile_assert(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.is_empty() || args.len() > 2 {
            return error_at("E4002", "`assert` expects 1 or 2 arguments", span);
        }
        let condition = self.compile_expr(&args[0], Some(&Ty::Bool))?;
        if condition.ty != Ty::Bool {
            return error_at("E4001", "`assert` expects a Bool", args[0].span);
        }

        let ok_bb = self.append_block("assert.ok");
        let fail_bb = self.append_block("assert.fail");
        self.builder
            .build_conditional_branch(condition.int_value(), ok_bb, fail_bb)
            .expect("branch on assertion");

        self.builder.position_at_end(fail_bb);
        let message = if args.len() == 2 {
            let value = self.compile_expr(&args[1], Some(&Ty::String))?;
            self.ensure_owned(value)
        } else {
            self.emit_string_literal("assertion failed")
        };
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic", &[message.basic()]);
        self.builder
            .build_unreachable()
            .expect("unreachable after assert");

        self.builder.position_at_end(ok_bb);
        Ok(CValue::unit())
    }

    fn compile_unary(
        &mut self,
        op: UnaryOp,
        operand: &Expr,
        span: Span,
        hint: Option<&Ty>,
    ) -> GResult<CValue<'ctx>> {
        match op {
            UnaryOp::Pos => self.compile_expr(operand, hint),
            UnaryOp::Neg => {
                // Fold a negated integer literal so `-9223372036854775808`
                // does not overflow while evaluating `0 - 9223372036854775808`.
                if let ExprKind::Int(raw) = &operand.kind {
                    if let Some((value, suffix)) = parse_int_literal(raw) {
                        let ty = match suffix {
                            Some(ty) => ty,
                            None => match hint {
                                Some(Ty::Int(ty)) => *ty,
                                _ => IntTy::I64,
                            },
                        };
                        let negated = -value;
                        let (min, max) = int_bounds(ty);
                        if negated < min || negated > max {
                            return error_at(
                                "E1004",
                                format!(
                                    "integer literal `-{raw}` is out of range for `{}`",
                                    ty.name()
                                ),
                                operand.span,
                            );
                        }
                        let int_ty = self.int_type(ty);
                        let constant = self.const_int_value(int_ty, negated);
                        return Ok(CValue::int(ty, constant));
                    }
                }
                let value = self.compile_expr(operand, None)?;
                if let Ty::Float(ty) = value.ty {
                    let negated = self
                        .builder
                        .build_float_neg(value.float_value(), "fneg")
                        .expect("float negate");
                    return Ok(CValue::float(ty, negated));
                }
                let Ty::Int(ty) = value.ty else {
                    return error_at(
                        "E4008",
                        "unary `-` requires a numeric operand",
                        operand.span,
                    );
                };
                let zero = self.int_type(ty).const_zero();
                self.checked_int_op(CValue::int(ty, zero), value, ty, CheckedOp::Sub, span)
            }
            UnaryOp::Not => {
                let value = self.compile_expr(operand, Some(&Ty::Bool))?;
                if value.ty != Ty::Bool {
                    return error_at("E4001", "logical `!` requires Bool", operand.span);
                }
                let negated = self
                    .builder
                    .build_not(value.int_value(), "not")
                    .expect("logical not");
                Ok(CValue::boolean(negated))
            }
            UnaryOp::BitNot => {
                let value = self.compile_expr(operand, None)?;
                if !matches!(value.ty, Ty::Int(_)) {
                    return error_at("E4008", "bitwise `~` requires an integer", operand.span);
                }
                let negated = self
                    .builder
                    .build_not(value.int_value(), "bitnot")
                    .expect("bitwise not");
                Ok(CValue::raw(value.ty.clone(), negated.into()))
            }
            UnaryOp::Ref { .. } => {
                let inner_ty = self.ty_of(operand)?;
                let ref_ty = Ty::Ref {
                    mutable: matches!(op, UnaryOp::Ref { mutable: true }),
                    inner: Box::new(inner_ty.clone()),
                };
                if is_composite(&inner_ty) {
                    let value = self.compile_expr(operand, None)?;
                    Ok(CValue::raw(ref_ty, value.basic()))
                } else {
                    let value = self.compile_expr(operand, Some(&inner_ty))?;
                    let alloca = self.entry_alloca(&inner_ty, "ref.temp");
                    self.builder
                        .build_store(alloca, value.basic())
                        .expect("store borrow temporary");
                    Ok(CValue::raw(ref_ty, alloca.into()))
                }
            }
        }
    }

    fn compile_binary(
        &mut self,
        left: &Expr,
        op: BinaryOp,
        right: &Expr,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            return self.compile_logic(left, op, right, span);
        }

        let left_value = self.compile_expr(left, None)?;
        let right_value = self.compile_expr(right, Some(&left_value.ty))?;
        let right_value = self.coerce(right_value, &left_value.ty, right.span)?;
        self.compile_binary_values(left_value, right_value, op, span)
    }

    fn compile_binary_values(
        &mut self,
        left: CValue<'ctx>,
        right: CValue<'ctx>,
        op: BinaryOp,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        // M5: `String + String` concatenation (checker already permits it).
        if matches!(op, BinaryOp::Add) && left.ty == Ty::String && right.ty == Ty::String {
            let joined = self
                .call_runtime_value("tess_str_concat", &[left.basic(), right.basic()])
                .expect("string concat")
                .into_pointer_value();
            self.release_temp(left);
            self.release_temp(right);
            return Ok(CValue::string(joined, true));
        }

        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                if let Ty::Float(ty) = left.ty {
                    let (lv, rv) = (left.float_value(), right.float_value());
                    let result = match op {
                        BinaryOp::Add => self.builder.build_float_add(lv, rv, "fadd"),
                        BinaryOp::Sub => self.builder.build_float_sub(lv, rv, "fsub"),
                        BinaryOp::Mul => self.builder.build_float_mul(lv, rv, "fmul"),
                        BinaryOp::Div => self.builder.build_float_div(lv, rv, "fdiv"),
                        BinaryOp::Rem => self.builder.build_float_rem(lv, rv, "frem"),
                        _ => unreachable!(),
                    }
                    .expect("float arithmetic");
                    return Ok(CValue::float(ty, result));
                }
                let Ty::Int(ty) = left.ty else {
                    return error_at("E4008", "arithmetic requires integer operands", span);
                };
                let checked = match op {
                    BinaryOp::Add => CheckedOp::Add,
                    BinaryOp::Sub => CheckedOp::Sub,
                    BinaryOp::Mul => CheckedOp::Mul,
                    BinaryOp::Div | BinaryOp::Rem => {
                        return self.compile_div_rem(left, right, ty, op, span)
                    }
                    _ => unreachable!(),
                };
                self.checked_int_op(left, right, ty, checked, span)
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                let predicate = if matches!(op, BinaryOp::Eq) {
                    IntPredicate::EQ
                } else {
                    IntPredicate::NE
                };
                let result = match left.ty {
                    Ty::Int(_) | Ty::Bool | Ty::Char => self
                        .builder
                        .build_int_compare(predicate, left.int_value(), right.int_value(), "cmp")
                        .expect("compare"),
                    Ty::Float(_) => {
                        let predicate = if matches!(op, BinaryOp::Eq) {
                            FloatPredicate::OEQ
                        } else {
                            FloatPredicate::ONE
                        };
                        self.builder
                            .build_float_compare(
                                predicate,
                                left.float_value(),
                                right.float_value(),
                                "fcmp",
                            )
                            .expect("float compare")
                    }
                    Ty::String => {
                        let equal = self
                            .call_runtime_value("tess_str_eq", &[left.basic(), right.basic()])
                            .expect("string equality");
                        self.release_temp(left);
                        self.release_temp(right);
                        let is_equal = self.i32_to_bool(equal);
                        if matches!(op, BinaryOp::Eq) {
                            is_equal
                        } else {
                            self.builder
                                .build_not(is_equal, "ne")
                                .expect("negate equality")
                        }
                    }
                    _ => return error_at("E4008", "comparison requires Int, Bool or String", span),
                };
                Ok(CValue::boolean(result))
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => match left.ty {
                Ty::Int(int) => {
                    let signed = int.is_signed();
                    let predicate = match (op, signed) {
                        (BinaryOp::Lt, true) => IntPredicate::SLT,
                        (BinaryOp::Le, true) => IntPredicate::SLE,
                        (BinaryOp::Gt, true) => IntPredicate::SGT,
                        (BinaryOp::Ge, true) => IntPredicate::SGE,
                        (BinaryOp::Lt, false) => IntPredicate::ULT,
                        (BinaryOp::Le, false) => IntPredicate::ULE,
                        (BinaryOp::Gt, false) => IntPredicate::UGT,
                        (BinaryOp::Ge, false) => IntPredicate::UGE,
                        _ => unreachable!(),
                    };
                    let result = self
                        .builder
                        .build_int_compare(predicate, left.int_value(), right.int_value(), "cmp")
                        .expect("compare");
                    Ok(CValue::boolean(result))
                }
                Ty::Char => {
                    let predicate = match op {
                        BinaryOp::Lt => IntPredicate::SLT,
                        BinaryOp::Le => IntPredicate::SLE,
                        BinaryOp::Gt => IntPredicate::SGT,
                        BinaryOp::Ge => IntPredicate::SGE,
                        _ => unreachable!(),
                    };
                    let result = self
                        .builder
                        .build_int_compare(predicate, left.int_value(), right.int_value(), "cmp")
                        .expect("compare");
                    Ok(CValue::boolean(result))
                }
                Ty::Float(_) => {
                    let predicate = match op {
                        BinaryOp::Lt => FloatPredicate::OLT,
                        BinaryOp::Le => FloatPredicate::OLE,
                        BinaryOp::Gt => FloatPredicate::OGT,
                        BinaryOp::Ge => FloatPredicate::OGE,
                        _ => unreachable!(),
                    };
                    let result = self
                        .builder
                        .build_float_compare(
                            predicate,
                            left.float_value(),
                            right.float_value(),
                            "fcmp",
                        )
                        .expect("float compare");
                    Ok(CValue::boolean(result))
                }
                Ty::String => {
                    let order = self
                        .call_runtime_value("tess_str_cmp", &[left.basic(), right.basic()])
                        .expect("string compare");
                    self.release_temp(left);
                    self.release_temp(right);
                    let zero = self.context.i32_type().const_zero();
                    let predicate = match op {
                        BinaryOp::Lt => IntPredicate::SLT,
                        BinaryOp::Le => IntPredicate::SLE,
                        BinaryOp::Gt => IntPredicate::SGT,
                        BinaryOp::Ge => IntPredicate::SGE,
                        _ => unreachable!(),
                    };
                    let result = self
                        .builder
                        .build_int_compare(predicate, order.into_int_value(), zero, "strcmp")
                        .expect("compare string order");
                    Ok(CValue::boolean(result))
                }
                _ => error_at("E4008", "ordering comparison requires Int or String", span),
            },
            BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr => {
                if !matches!(left.ty, Ty::Int(_)) {
                    return error_at("E4008", "bitwise operators require integers", span);
                }
                let result = match op {
                    BinaryOp::BitAnd => {
                        self.builder
                            .build_and(left.int_value(), right.int_value(), "and")
                    }
                    BinaryOp::BitOr => {
                        self.builder
                            .build_or(left.int_value(), right.int_value(), "or")
                    }
                    BinaryOp::BitXor => {
                        self.builder
                            .build_xor(left.int_value(), right.int_value(), "xor")
                    }
                    BinaryOp::Shl => {
                        self.builder
                            .build_left_shift(left.int_value(), right.int_value(), "shl")
                    }
                    BinaryOp::Shr => self.builder.build_right_shift(
                        left.int_value(),
                        right.int_value(),
                        matches!(left.ty, Ty::Int(int) if int.is_signed()),
                        "shr",
                    ),
                    _ => unreachable!(),
                }
                .expect("bitwise operation");
                Ok(CValue::raw(left.ty.clone(), result.into()))
            }
            BinaryOp::And | BinaryOp::Or => unreachable!("handled by compile_logic"),
        }
    }

    fn compile_logic(
        &mut self,
        left: &Expr,
        op: BinaryOp,
        right: &Expr,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let left_value = self.compile_expr(left, Some(&Ty::Bool))?;
        if left_value.ty != Ty::Bool {
            return error_at("E4001", "logical operators require Bool operands", span);
        }

        let rhs_bb = self.append_block("logic.rhs");
        let end_bb = self.append_block("logic.end");
        let is_and = matches!(op, BinaryOp::And);
        if is_and {
            self.builder
                .build_conditional_branch(left_value.int_value(), rhs_bb, end_bb)
                .expect("short-circuit and");
        } else {
            self.builder
                .build_conditional_branch(left_value.int_value(), end_bb, rhs_bb)
                .expect("short-circuit or");
        }
        let left_block = self.builder.get_insert_block().expect("left block");

        self.builder.position_at_end(rhs_bb);
        let right_value = self.compile_expr(right, Some(&Ty::Bool))?;
        if right_value.ty != Ty::Bool {
            return error_at("E4001", "logical operators require Bool operands", span);
        }
        let right_block = self.builder.get_insert_block().expect("right block");
        self.builder
            .build_unconditional_branch(end_bb)
            .expect("branch to logic end");

        self.builder.position_at_end(end_bb);
        let phi = self
            .builder
            .build_phi(self.context.bool_type(), "logic")
            .expect("logic phi");
        phi.add_incoming(&[
            (&left_value.int_value() as &dyn BasicValue<'ctx>, left_block),
            (
                &right_value.int_value() as &dyn BasicValue<'ctx>,
                right_block,
            ),
        ]);
        Ok(CValue::raw(Ty::Bool, phi.as_basic_value()))
    }

    fn compile_div_rem(
        &mut self,
        left: CValue<'ctx>,
        right: CValue<'ctx>,
        ty: IntTy,
        op: BinaryOp,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let int_ty = self.int_type(ty);
        let zero = int_ty.const_zero();
        let is_zero = self
            .builder
            .build_int_compare(IntPredicate::EQ, right.int_value(), zero, "is_zero")
            .expect("zero check");
        let div_bb = self.append_block("div.ok");
        let panic_bb = self.append_block("div.zero");
        self.builder
            .build_conditional_branch(is_zero, panic_bb, div_bb)
            .expect("branch on zero divisor");

        self.builder.position_at_end(panic_bb);
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic_div_zero", &[]);
        self.builder.build_unreachable().expect("unreachable");

        self.builder.position_at_end(div_bb);
        if ty.is_signed() {
            let bits = int_ty.get_bit_width();
            let min = self.const_int_value(int_ty, -(1i128 << (bits - 1)));
            let at_min = self
                .builder
                .build_int_compare(IntPredicate::EQ, left.int_value(), min, "at_min")
                .expect("min check");
            let minus_one = self.const_int_value(int_ty, -1);
            let at_minus_one = self
                .builder
                .build_int_compare(
                    IntPredicate::EQ,
                    right.int_value(),
                    minus_one,
                    "at_minus_one",
                )
                .expect("minus one check");
            let overflow = self
                .builder
                .build_and(at_min, at_minus_one, "div_overflow")
                .expect("overflow check");
            let ok_bb = self.append_block("div.safe");
            let overflow_bb = self.append_block("div.overflow");
            self.builder
                .build_conditional_branch(overflow, overflow_bb, ok_bb)
                .expect("branch on division overflow");
            self.builder.position_at_end(overflow_bb);
            self.emit_set_loc(span);
            self.call_runtime_void("tess_panic_overflow", &[]);
            self.builder.build_unreachable().expect("unreachable");
            self.builder.position_at_end(ok_bb);
        }

        let result = match (op, ty.is_signed()) {
            (BinaryOp::Div, true) => {
                self.builder
                    .build_int_signed_div(left.int_value(), right.int_value(), "div")
            }
            (BinaryOp::Div, false) => {
                self.builder
                    .build_int_unsigned_div(left.int_value(), right.int_value(), "div")
            }
            (BinaryOp::Rem, true) => {
                self.builder
                    .build_int_signed_rem(left.int_value(), right.int_value(), "rem")
            }
            (BinaryOp::Rem, false) => {
                self.builder
                    .build_int_unsigned_rem(left.int_value(), right.int_value(), "rem")
            }
            _ => unreachable!(),
        }
        .expect("division");
        let _ = span;
        Ok(CValue::int(ty, result))
    }

    fn checked_int_op(
        &mut self,
        left: CValue<'ctx>,
        right: CValue<'ctx>,
        ty: IntTy,
        op: CheckedOp,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let int_ty = self.int_type(ty);
        let bits = int_ty.get_bit_width();
        let prefix = if ty.is_signed() { 's' } else { 'u' };
        let suffix = match op {
            CheckedOp::Add => "add",
            CheckedOp::Sub => "sub",
            CheckedOp::Mul => "mul",
        };
        let name = format!("llvm.{prefix}{suffix}.with.overflow.i{bits}");
        let bool_ty = self.context.bool_type();
        let struct_ty: StructType<'ctx> = self.context.struct_type(
            &[int_ty.as_basic_type_enum(), bool_ty.as_basic_type_enum()],
            false,
        );
        let function = match self.module.get_function(&name) {
            Some(function) => function,
            None => {
                let fn_ty = struct_ty.fn_type(&[int_ty.into(), int_ty.into()], false);
                self.module.add_function(&name, fn_ty, None)
            }
        };

        let call = self
            .builder
            .build_call(
                function,
                &[left.int_value().into(), right.int_value().into()],
                "checked",
            )
            .expect("overflow intrinsic");
        let ValueKind::Basic(aggregate) = call.try_as_basic_value() else {
            return error_at("E4008", "overflow intrinsic returned no value", span);
        };
        let aggregate = aggregate.into_struct_value();
        let value = self
            .builder
            .build_extract_value(aggregate, 0, "value")
            .expect("extract result")
            .into_int_value();
        let overflow = self
            .builder
            .build_extract_value(aggregate, 1, "overflow")
            .expect("extract overflow")
            .into_int_value();

        let ok_bb = self.append_block("arith.ok");
        let panic_bb = self.append_block("arith.overflow");
        self.builder
            .build_conditional_branch(overflow, panic_bb, ok_bb)
            .expect("branch on overflow");

        self.builder.position_at_end(panic_bb);
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic_overflow", &[]);
        self.builder.build_unreachable().expect("unreachable");

        self.builder.position_at_end(ok_bb);
        Ok(CValue::int(ty, value))
    }

    fn compile_cast(
        &mut self,
        inner: &Expr,
        target: &TypeExpr,
        unchecked: bool,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let destination = self.resolve_type(target)?;
        // Do not hint the inner expression with the destination type: a
        // literal such as `300 as UInt8` must be materialised at its natural
        // type first so the narrowing check can detect the overflow.
        let value = self.compile_expr(inner, None)?;
        match (value.ty.clone(), destination) {
            (Ty::Int(from), Ty::Int(to)) => {
                if from == to {
                    return Ok(value);
                }
                let from_bits = self.int_type(from).get_bit_width();
                let to_bits = self.int_type(to).get_bit_width();
                let destination_ty = self.int_type(to);
                if to_bits < from_bits && !unchecked {
                    self.check_range(value.int_value(), from, to, span)?;
                }
                let casted = if to_bits < from_bits {
                    self.builder
                        .build_int_truncate(value.int_value(), destination_ty, "cast")
                } else if to_bits > from_bits && from.is_signed() {
                    self.builder
                        .build_int_s_extend(value.int_value(), destination_ty, "cast")
                } else if to_bits > from_bits {
                    self.builder
                        .build_int_z_extend(value.int_value(), destination_ty, "cast")
                } else {
                    Ok(value.int_value())
                }
                .expect("cast");
                Ok(CValue::int(to, casted))
            }
            (Ty::Char, Ty::Int(to)) => {
                // A `Char` is an unsigned 32-bit scalar value.
                let destination_ty = self.int_type(to);
                let to_bits = destination_ty.get_bit_width();
                if to_bits < 32 && !unchecked {
                    self.check_unsigned_upper(value.int_value(), to_bits, span)?;
                }
                let casted = if to_bits < 32 {
                    self.builder
                        .build_int_truncate(value.int_value(), destination_ty, "cast")
                } else if to_bits > 32 {
                    self.builder
                        .build_int_z_extend(value.int_value(), destination_ty, "cast")
                } else {
                    Ok(value.int_value())
                }
                .expect("char to int");
                Ok(CValue::int(to, casted))
            }
            (Ty::Int(from), Ty::Char) => {
                let destination_ty = self.context.i32_type();
                if !unchecked {
                    self.check_int_to_char(value.int_value(), from, span)?;
                }
                let from_bits = self.int_type(from).get_bit_width();
                let casted = if from_bits < 32 {
                    self.builder
                        .build_int_z_extend(value.int_value(), destination_ty, "cast")
                } else if from_bits > 32 {
                    self.builder
                        .build_int_truncate(value.int_value(), destination_ty, "cast")
                } else {
                    Ok(value.int_value())
                }
                .expect("int to char");
                Ok(CValue::char(casted))
            }
            (Ty::Char, Ty::Char) => Ok(value),
            (Ty::Int(from), Ty::Float(to)) => {
                let destination_ty = match to {
                    FloatTy::F32 => self.context.f32_type(),
                    FloatTy::F64 => self.context.f64_type(),
                };
                let casted = if from.is_signed() {
                    self.builder.build_signed_int_to_float(
                        value.int_value(),
                        destination_ty,
                        "cast",
                    )
                } else {
                    self.builder.build_unsigned_int_to_float(
                        value.int_value(),
                        destination_ty,
                        "cast",
                    )
                }
                .expect("int to float");
                Ok(CValue::float(to, casted))
            }
            (Ty::Float(from), Ty::Float(to)) => {
                if from == to {
                    return Ok(value);
                }
                let destination_ty = match to {
                    FloatTy::F32 => self.context.f32_type(),
                    FloatTy::F64 => self.context.f64_type(),
                };
                let narrowing = matches!((from, to), (FloatTy::F64, FloatTy::F32));
                if narrowing && !unchecked {
                    self.check_float_narrow(value.float_value(), span)?;
                }
                let casted = if narrowing {
                    self.builder
                        .build_float_trunc(value.float_value(), destination_ty, "cast")
                } else {
                    self.builder
                        .build_float_ext(value.float_value(), destination_ty, "cast")
                }
                .expect("float to float");
                Ok(CValue::float(to, casted))
            }
            (Ty::Float(from), Ty::Int(to)) => {
                let destination_ty = self.int_type(to);
                if !unchecked {
                    self.check_float_to_int(value.float_value(), from, to, span)?;
                }
                let casted = if to.is_signed() {
                    self.builder.build_float_to_signed_int(
                        value.float_value(),
                        destination_ty,
                        "cast",
                    )
                } else {
                    self.builder.build_float_to_unsigned_int(
                        value.float_value(),
                        destination_ty,
                        "cast",
                    )
                }
                .expect("float to int");
                Ok(CValue::int(to, casted))
            }
            (from, to) => unsupported(&format!("casts from `{from}` to `{to}`"), span),
        }
    }

    /// Emit `panic[R1001]` when `bad` is true, continuing on the false branch.
    fn guard_overflow(&mut self, bad: IntValue<'ctx>, span: Span, label: &str) -> GResult<()> {
        let ok_bb = self.append_block(&format!("{label}.ok"));
        let panic_bb = self.append_block(&format!("{label}.overflow"));
        self.builder
            .build_conditional_branch(bad, panic_bb, ok_bb)
            .expect("branch on overflow guard");
        self.builder.position_at_end(panic_bb);
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic_overflow", &[]);
        self.builder.build_unreachable().expect("unreachable");
        self.builder.position_at_end(ok_bb);
        Ok(())
    }

    /// Reject an unsigned value that does not fit into `to_bits`.
    fn check_unsigned_upper(
        &mut self,
        value: IntValue<'ctx>,
        to_bits: u32,
        span: Span,
    ) -> GResult<()> {
        let source_ty = value.get_type();
        let max = self.const_int_value(source_ty, (1i128 << to_bits) - 1);
        let above = self
            .builder
            .build_int_compare(IntPredicate::UGT, value, max, "above")
            .expect("unsigned upper bound");
        self.guard_overflow(above, span, "cast")
    }

    /// `Int as Char` must stay within the Unicode scalar range.
    fn check_int_to_char(&mut self, value: IntValue<'ctx>, from: IntTy, span: Span) -> GResult<()> {
        let source_ty = self.int_type(from);
        let max = self.const_int_value(source_ty, 0x10FFFF);
        let above = self
            .builder
            .build_int_compare(IntPredicate::UGT, value, max, "char.above")
            .expect("char upper bound");
        let bad = if from.is_signed() {
            let below = self
                .builder
                .build_int_compare(
                    IntPredicate::SLT,
                    value,
                    source_ty.const_zero(),
                    "char.below",
                )
                .expect("char lower bound");
            self.builder
                .build_or(below, above, "char.range")
                .expect("char range")
        } else {
            above
        };
        self.guard_overflow(bad, span, "cast")
    }

    /// `Float64 as Float32` must not overflow the narrower representation.
    fn check_float_narrow(&mut self, value: FloatValue<'ctx>, span: Span) -> GResult<()> {
        let max_value = self.context.f64_type().const_float(f32::MAX as f64);
        let min_value = self.context.f64_type().const_float(-(f32::MAX as f64));
        let above = self
            .builder
            .build_float_compare(FloatPredicate::OGT, value, max_value, "narrow.above")
            .expect("float narrow upper");
        let below = self
            .builder
            .build_float_compare(FloatPredicate::OLT, value, min_value, "narrow.below")
            .expect("float narrow lower");
        let bad = self
            .builder
            .build_or(above, below, "narrow.range")
            .expect("float narrow range");
        self.guard_overflow(bad, span, "cast")
    }

    /// `Float as Int` rejects NaN and out-of-range values (R1001).
    fn check_float_to_int(
        &mut self,
        value: FloatValue<'ctx>,
        from: FloatTy,
        to: IntTy,
        span: Span,
    ) -> GResult<()> {
        let float_ty = match from {
            FloatTy::F32 => self.context.f32_type(),
            FloatTy::F64 => self.context.f64_type(),
        };
        let bits = self.int_type(to).get_bit_width();
        let (lo, hi) = if to.is_signed() {
            (-(2f64.powi(bits as i32 - 1)), 2f64.powi(bits as i32 - 1))
        } else {
            (0.0, 2f64.powi(bits as i32))
        };
        let lower = self
            .builder
            .build_float_compare(
                FloatPredicate::OGE,
                value,
                float_ty.const_float(lo),
                "f2i.lower",
            )
            .expect("float to int lower");
        let upper = self
            .builder
            .build_float_compare(
                FloatPredicate::OLT,
                value,
                float_ty.const_float(hi),
                "f2i.upper",
            )
            .expect("float to int upper");
        let in_range = self
            .builder
            .build_and(lower, upper, "f2i.range")
            .expect("float to int range");
        let bad = self
            .builder
            .build_not(in_range, "f2i.bad")
            .expect("float to int bad");
        self.guard_overflow(bad, span, "cast")
    }

    fn check_range(
        &mut self,
        value: IntValue<'ctx>,
        from: IntTy,
        to: IntTy,
        span: Span,
    ) -> GResult<()> {
        let source_ty = self.int_type(from);
        let to_bits = self.int_type(to).get_bit_width();

        let min = if from.is_signed() && to.is_signed() {
            self.const_int_value(source_ty, -(1i128 << (to_bits - 1)))
        } else {
            source_ty.const_zero()
        };
        let max = if to.is_signed() {
            self.const_int_value(source_ty, (1i128 << (to_bits - 1)) - 1)
        } else {
            self.const_int_value(source_ty, (1i128 << to_bits) - 1)
        };

        let signed = from.is_signed();
        let below = self
            .builder
            .build_int_compare(
                if signed {
                    IntPredicate::SLT
                } else {
                    IntPredicate::ULT
                },
                value,
                min,
                "below",
            )
            .expect("range lower bound");
        let above = self
            .builder
            .build_int_compare(
                if signed {
                    IntPredicate::SGT
                } else {
                    IntPredicate::UGT
                },
                value,
                max,
                "above",
            )
            .expect("range upper bound");
        let out_of_range = self
            .builder
            .build_or(below, above, "out_of_range")
            .expect("range check");
        let ok_bb = self.append_block("cast.ok");
        let panic_bb = self.append_block("cast.overflow");
        self.builder
            .build_conditional_branch(out_of_range, panic_bb, ok_bb)
            .expect("branch on cast range");
        self.builder.position_at_end(panic_bb);
        self.emit_set_loc(span);
        self.call_runtime_void("tess_panic_overflow", &[]);
        self.builder.build_unreachable().expect("unreachable");
        self.builder.position_at_end(ok_bb);
        Ok(())
    }

    // ------------------------------------------------------------------
    // M3: aggregates
    // ------------------------------------------------------------------

    fn compile_struct_literal(
        &mut self,
        _ty: &crate::ast::Path,
        fields: &[FieldInit],
        expr: &Expr,
    ) -> GResult<CValue<'ctx>> {
        let ty = self.ty_of(expr)?;
        let inst = self.struct_inst(&ty)?;
        let struct_ty = self.struct_llvm_ty(&ty, &inst);
        let size = self.struct_inst_size(&inst);
        let pointer = self.alloc_object(size);

        for (index, field) in inst.fields.iter().enumerate() {
            let value_expr = fields
                .iter()
                .find(|init| init.name.name == field.name)
                .map(|init| &init.value)
                .or(field.default.as_ref());
            let Some(value_expr) = value_expr else {
                continue;
            };
            let value = self.compile_expr(value_expr, Some(&field.ty))?;
            let value = self.coerce(value, &field.ty, value_expr.span)?;
            let value = self.ensure_owned(value);
            let stored = self.stored_value(&field.ty, value);
            let field_ptr = self
                .builder
                .build_struct_gep(struct_ty, pointer, index as u32, "field.init")
                .expect("struct field address");
            self.builder
                .build_store(field_ptr, stored)
                .expect("store struct field");
        }

        Ok(CValue::owned_composite(ty, pointer))
    }

    fn compile_field(&mut self, receiver: &Expr, field: &str, span: Span) -> GResult<CValue<'ctx>> {
        let base_ty = self.auto_deref_ty(&self.ty_of(receiver)?);
        let inst = self.struct_inst(&base_ty)?;
        let index = inst
            .fields
            .iter()
            .position(|item| item.name == field)
            .ok_or_else(|| {
                Diagnostic::error("E4005", format!("struct has no field `{field}`"), span)
            })?;
        let object = self.object_pointer(receiver)?;
        let struct_ty = self.struct_llvm_ty(&base_ty, &inst);
        let field_ptr = self
            .builder
            .build_struct_gep(struct_ty, object, index as u32, "field")
            .expect("field address");
        let field_ty = inst.fields[index].ty.clone();
        let loaded = self
            .builder
            .build_load(self.llvm_value_type_or_i8(&field_ty), field_ptr, "field")
            .expect("load field");
        self.materialize_load(&field_ty, loaded)
    }

    fn compile_index(&mut self, target: &Expr, index: &Expr, span: Span) -> GResult<CValue<'ctx>> {
        let array_ty = self.auto_deref_ty(&self.ty_of(target)?);
        let elem_ty = match &array_ty {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            other => return error_at("E4001", format!("cannot index into `{other}`"), target.span),
        };
        let object = self.compile_expr(target, None)?.pointer();
        let element = self.array_element_pointer(object, &array_ty, index)?;
        let loaded = self
            .builder
            .build_load(self.llvm_value_type_or_i8(&elem_ty), element, "index")
            .expect("load element");
        let _ = span;
        self.materialize_load(&elem_ty, loaded)
    }

    fn array_element_pointer(
        &mut self,
        object: PointerValue<'ctx>,
        array_ty: &Ty,
        index: &Expr,
    ) -> GResult<PointerValue<'ctx>> {
        let elem_ty = match array_ty {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            _ => return unsupported("indexing a non-array", index.span),
        };
        let index_value = self.compile_expr(index, Some(&Ty::int_default()))?;
        let index_value = self.coerce(index_value, &Ty::int_default(), index.span)?;
        let index_value = index_value.int_value();

        let array_struct = self.array_llvm_ty();
        let i64_ty = self.context.i64_type();
        let len = self
            .builder
            .build_load(
                i64_ty,
                self.builder
                    .build_struct_gep(array_struct, object, 0, "arr.len")
                    .expect("array len field"),
                "arr.len",
            )
            .expect("load array len")
            .into_int_value();
        let data = self
            .builder
            .build_load(
                self.ptr_type(),
                self.builder
                    .build_struct_gep(array_struct, object, 1, "arr.data")
                    .expect("array data field"),
                "arr.data",
            )
            .expect("load array data")
            .into_pointer_value();

        let below = self
            .builder
            .build_int_compare(
                IntPredicate::SLT,
                index_value,
                i64_ty.const_zero(),
                "idx.neg",
            )
            .expect("index lower bound");
        let above = self
            .builder
            .build_int_compare(IntPredicate::SGE, index_value, len, "idx.over")
            .expect("index upper bound");
        let out_of_bounds = self
            .builder
            .build_or(below, above, "idx.bad")
            .expect("index bounds");
        let ok_bb = self.append_block("index.ok");
        let panic_bb = self.append_block("index.panic");
        self.builder
            .build_conditional_branch(out_of_bounds, panic_bb, ok_bb)
            .expect("branch on index bounds");

        self.builder.position_at_end(panic_bb);
        self.emit_set_loc(index.span);
        self.call_runtime_void("tess_panic_bounds", &[index_value.into(), len.into()]);
        self.builder.build_unreachable().expect("unreachable");

        self.builder.position_at_end(ok_bb);
        let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
        let pointer = unsafe {
            self.builder
                .build_gep(elem_llvm, data, &[index_value], "arr.element")
        }
        .expect("element address");
        Ok(pointer)
    }

    fn compile_array(&mut self, elems: &[Expr], expr: &Expr) -> GResult<CValue<'ctx>> {
        let ty = self.ty_of(expr)?;
        let elem_ty = match &ty {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            _ => return unsupported("array literals of unknown type", expr.span),
        };
        let len = elems.len() as u64;
        let object = self.alloc_array(&elem_ty, len);

        for (index, element) in elems.iter().enumerate() {
            let value = self.compile_expr(element, Some(&elem_ty))?;
            let value = self.coerce(value, &elem_ty, element.span)?;
            let value = self.ensure_owned(value);
            let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
            let pointer = self
                .array_data_pointer(object)
                .and_then(|data| {
                    unsafe {
                        self.builder.build_gep(
                            elem_llvm,
                            data,
                            &[self.context.i64_type().const_int(index as u64, false)],
                            "array.element",
                        )
                    }
                    .ok()
                })
                .expect("array element address");
            self.builder
                .build_store(pointer, value.basic())
                .expect("store array element");
        }

        Ok(CValue::owned_composite(ty, object))
    }

    fn compile_array_repeat(
        &mut self,
        elem: &Expr,
        len: &Expr,
        expr: &Expr,
    ) -> GResult<CValue<'ctx>> {
        let ty = self.ty_of(expr)?;
        let elem_ty = match &ty {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            _ => return unsupported("array literals of unknown type", expr.span),
        };
        let ExprKind::Int(raw) = &len.kind else {
            return unsupported("non-literal array repetition", len.span);
        };
        let Some((count, _)) = parse_int_literal(raw) else {
            return error_at("E1004", format!("invalid array length `{raw}`"), len.span);
        };
        let count = count as u64;
        let object = self.alloc_array(&elem_ty, count);
        let value = self.compile_expr(elem, Some(&elem_ty))?;
        let value = self.coerce(value, &elem_ty, elem.span)?;
        let value = self.ensure_owned(value);
        let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
        for index in 0..count {
            // One buffer owns one reference per element; extra repetitions
            // retain the shared String value.
            if index > 0 && elem_ty == Ty::String {
                self.call_runtime_value("tess_str_retain", &[value.basic()])
                    .expect("retain repeated string");
            }
            let pointer = self
                .array_data_pointer(object)
                .and_then(|data| {
                    unsafe {
                        self.builder.build_gep(
                            elem_llvm,
                            data,
                            &[self.context.i64_type().const_int(index, false)],
                            "array.repeat",
                        )
                    }
                    .ok()
                })
                .expect("array element address");
            self.builder
                .build_store(pointer, value.basic())
                .expect("store repeated element");
        }
        Ok(CValue::owned_composite(ty, object))
    }

    fn compile_try(&mut self, inner: &Expr, span: Span) -> GResult<CValue<'ctx>> {
        let inner_ty = self.ty_of(inner)?;
        let value = self.compile_expr(inner, Some(&inner_ty))?;
        let object = value.pointer();

        let tag = match &inner_ty {
            Ty::Option(_) | Ty::Result(_, _) => 1usize,
            other => {
                return error_at(
                    "E4001",
                    format!("`?` requires Option or Result, found `{other}`"),
                    span,
                )
            }
        };

        let current = self.enum_tag(object, &inner_ty, "try.tag")?;
        let is_bad = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                current,
                self.context.i64_type().const_int(tag as u64, false),
                "try.bad",
            )
            .expect("compare try tag");
        let bad_bb = self.append_block("try.bad");
        let ok_bb = self.append_block("try.ok");
        self.builder
            .build_conditional_branch(is_bad, bad_bb, ok_bb)
            .expect("branch on try");

        self.builder.position_at_end(bad_bb);
        let bad_value = match &self.fn_ret {
            Ty::Result(_, _) => {
                let err = self.enum_field_value(object, &inner_ty, 1, 0, "try.err");
                let err = self.ensure_owned(err);
                self.construct_variant_value(&self.fn_ret.clone(), 1, &[err])?
            }
            Ty::Option(_) => self.construct_variant_value(&self.fn_ret.clone(), 1, &[])?,
            other => {
                return error_at(
                    "E4001",
                    format!("`?` cannot propagate into `{other}`"),
                    span,
                )
            }
        };
        self.emit_release_all_scopes();
        self.emit_frame_pop();
        self.builder
            .build_return(Some(&bad_value.basic()))
            .expect("return early");

        self.builder.position_at_end(ok_bb);
        let good = self.enum_field_value(object, &inner_ty, 0, 0, "try.ok");
        Ok(self.ensure_owned(good))
    }

    fn values_equal(
        &mut self,
        left: &CValue<'ctx>,
        right: &CValue<'ctx>,
        span: Span,
    ) -> GResult<IntValue<'ctx>> {
        match (&left.ty, &right.ty) {
            (Ty::Int(_), Ty::Int(_)) | (Ty::Bool, Ty::Bool) | (Ty::Char, Ty::Char) => Ok(self
                .builder
                .build_int_compare(IntPredicate::EQ, left.int_value(), right.int_value(), "eq")
                .expect("literal compare")),
            (Ty::Float(_), Ty::Float(_)) => Ok(self
                .builder
                .build_float_compare(
                    FloatPredicate::OEQ,
                    left.float_value(),
                    right.float_value(),
                    "feq",
                )
                .expect("float literal compare")),
            (Ty::String, Ty::String) => {
                let equal = self
                    .call_runtime_value("tess_str_eq", &[left.basic(), right.basic()])
                    .expect("string compare");
                Ok(self.i32_to_bool(equal))
            }
            _ => error_at("E4008", "unsupported literal pattern", span),
        }
    }

    // ------------------------------------------------------------------
    // Method dispatch
    // ------------------------------------------------------------------

    fn compile_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let receiver_ty = self.ty_of(receiver)?;
        let base = self.auto_deref_ty(&receiver_ty);

        match &base {
            Ty::String => {
                return self.compile_string_method(receiver, &receiver_ty, method, args, span)
            }
            Ty::Int(_) | Ty::Bool | Ty::Float(_) | Ty::Char => {
                return self.compile_primitive_method(receiver, &base, method, args, span)
            }
            Ty::Array(_) | Ty::ArrayN(_, _) => {
                return self.compile_array_method(receiver, &base, method, args, span)
            }
            Ty::Option(_) | Ty::Result(_, _) => {
                return self.compile_option_result_method(receiver, &base, method, args, span)
            }
            _ => {}
        }

        let Some(method_ref) = self.find_method(&base, method) else {
            return error_at(
                "E4006",
                format!("type `{base}` has no method `{method}`"),
                span,
            );
        };
        let subst = self.infer_method_subst(&method_ref, &base, args, false)?;
        let fn_value = self.ensure_method_function(&method_ref, &subst, &base)?;
        self.call_method_function(
            fn_value,
            &method_ref,
            &subst,
            &base,
            Some(receiver),
            args,
            span,
        )
    }

    fn compile_string_method(
        &mut self,
        receiver: &Expr,
        receiver_ty: &Ty,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let mut receiver_value = self.compile_expr(receiver, Some(&Ty::String))?;
        if is_reference(receiver_ty) {
            receiver_value = self.deref_value(receiver_value)?;
        }

        match method {
            "len" if args.is_empty() => {
                let length = self
                    .call_runtime_value("tess_str_len", &[receiver_value.basic()])
                    .expect("string length");
                self.release_temp(receiver_value);
                Ok(CValue::int(IntTy::I64, length.into_int_value()))
            }
            "contains" | "starts_with" | "ends_with" if args.len() == 1 => {
                let needle = self.compile_expr(&args[0], Some(&Ty::String))?;
                if needle.ty != Ty::String {
                    return error_at("E4001", "string predicate expects a String", args[0].span);
                }
                let needle = self.ensure_owned(needle);
                let runtime = match method {
                    "contains" => "tess_str_contains",
                    "starts_with" => "tess_str_starts_with",
                    _ => "tess_str_ends_with",
                };
                let result = self
                    .call_runtime_value(runtime, &[receiver_value.basic(), needle.basic()])
                    .expect("string predicate");
                self.release_temp(receiver_value);
                self.release_temp(needle);
                Ok(CValue::boolean(self.i32_to_bool(result)))
            }
            "trim" | "to_upper" | "to_lower" if args.is_empty() => {
                let runtime = match method {
                    "trim" => "tess_str_trim",
                    "to_upper" => "tess_str_to_upper",
                    _ => "tess_str_to_lower",
                };
                let result = self
                    .call_runtime_value(runtime, &[receiver_value.basic()])
                    .expect("string transform");
                self.release_temp(receiver_value);
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            "to_string" if args.is_empty() => Ok(receiver_value),
            "split" if args.len() == 1 => {
                let separator = self.compile_expr(&args[0], Some(&Ty::String))?;
                if separator.ty != Ty::String {
                    return error_at("E4001", "split expects a String separator", args[0].span);
                }
                let separator = self.ensure_owned(separator);
                let result = self
                    .call_runtime_value(
                        "tess_str_split",
                        &[receiver_value.basic(), separator.basic()],
                    )
                    .expect("split")
                    .into_pointer_value();
                self.release_temp(receiver_value);
                self.release_temp(separator);
                Ok(CValue::owned_composite(
                    Ty::Array(Box::new(Ty::String)),
                    result,
                ))
            }
            "chars" if args.is_empty() => {
                let result = self
                    .call_runtime_value("tess_str_chars", &[receiver_value.basic()])
                    .expect("string chars")
                    .into_pointer_value();
                self.release_temp(receiver_value);
                Ok(CValue::owned_composite(
                    Ty::Array(Box::new(Ty::String)),
                    result,
                ))
            }
            "parse_int" if args.is_empty() => {
                let out = self.entry_alloca(&Ty::int_default(), "parse.value");
                let ok = self
                    .call_runtime_value("tess_str_parse_int", &[receiver_value.basic(), out.into()])
                    .expect("parse_int")
                    .into_int_value();
                self.release_temp(receiver_value);
                let ty = Ty::Option(Box::new(Ty::int_default()));
                let zero = self.context.i32_type().const_zero();
                let parsed = self
                    .builder
                    .build_int_compare(IntPredicate::NE, ok, zero, "parse.ok")
                    .expect("parse compare");
                let some_bb = self.append_block("parse.some");
                let none_bb = self.append_block("parse.none");
                let merge = self.append_block("parse.end");
                self.builder
                    .build_conditional_branch(parsed, some_bb, none_bb)
                    .expect("branch on parse");

                self.builder.position_at_end(some_bb);
                let value = self
                    .builder
                    .build_load(self.context.i64_type(), out, "parse.load")
                    .expect("load parsed value")
                    .into_int_value();
                let some =
                    self.construct_variant_value(&ty, 0, &[CValue::int(IntTy::I64, value)])?;
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("parse some");
                let some_block = some_bb;

                self.builder.position_at_end(none_bb);
                let none = self.construct_variant_value(&ty, 1, &[])?;
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("parse none");
                let none_block = none_bb;

                self.builder.position_at_end(merge);
                let phi = self
                    .builder
                    .build_phi(self.ptr_type(), "parse.result")
                    .expect("parse phi");
                phi.add_incoming(&[
                    (&some.pointer() as &dyn BasicValue<'ctx>, some_block),
                    (&none.pointer() as &dyn BasicValue<'ctx>, none_block),
                ]);
                Ok(CValue::owned_composite(
                    ty,
                    phi.as_basic_value().into_pointer_value(),
                ))
            }
            _ => unsupported(&format!("String method `{method}`"), span),
        }
    }

    fn compile_primitive_method(
        &mut self,
        receiver: &Expr,
        base: &Ty,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let value = self.compile_expr(receiver, Some(base))?;
        match (base, method) {
            (Ty::Int(_), "to_string") if args.is_empty() => {
                let value = self.coerce(value, &Ty::Int(IntTy::I64), receiver.span)?;
                let result = self
                    .call_runtime_value("tess_i64_to_str", &[value.basic()])
                    .expect("int to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (Ty::Bool, "to_string") if args.is_empty() => {
                let widened = self
                    .builder
                    .build_int_z_extend(value.int_value(), self.context.i32_type(), "bool.i32")
                    .expect("widen bool");
                let result = self
                    .call_runtime_value("tess_bool_to_str", &[widened.into()])
                    .expect("bool to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (Ty::Float(FloatTy::F32), "to_string") if args.is_empty() => {
                let result = self
                    .call_runtime_value("tess_f32_to_str", &[value.float_value().into()])
                    .expect("float to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (Ty::Float(FloatTy::F64), "to_string") if args.is_empty() => {
                let result = self
                    .call_runtime_value("tess_f64_to_str", &[value.float_value().into()])
                    .expect("float to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (Ty::Char, "to_string") if args.is_empty() => {
                let result = self
                    .call_runtime_value("tess_char_to_str", &[value.int_value().into()])
                    .expect("char to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (Ty::Int(_), "abs") if args.is_empty() => Ok(value),
            _ => unsupported(&format!("method `{method}` on `{base}`"), span),
        }
    }

    fn compile_array_method(
        &mut self,
        receiver: &Expr,
        base: &Ty,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let elem_ty = match base {
            Ty::Array(elem) | Ty::ArrayN(elem, _) => (**elem).clone(),
            _ => unreachable!(),
        };
        let object = self.compile_expr(receiver, None)?.pointer();
        let array_struct = self.array_llvm_ty();
        let i64_ty = self.context.i64_type();

        match method {
            "len" if args.is_empty() => {
                let len = self
                    .builder
                    .build_load(
                        i64_ty,
                        self.builder
                            .build_struct_gep(array_struct, object, 0, "array.len")
                            .expect("array len"),
                        "array.len",
                    )
                    .expect("load array len");
                Ok(CValue::int(IntTy::I64, len.into_int_value()))
            }
            "is_empty" if args.is_empty() => {
                let len = self
                    .builder
                    .build_load(
                        i64_ty,
                        self.builder
                            .build_struct_gep(array_struct, object, 0, "array.len")
                            .expect("array len"),
                        "array.len",
                    )
                    .expect("load array len")
                    .into_int_value();
                let empty = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, len, i64_ty.const_zero(), "array.empty")
                    .expect("array empty");
                Ok(CValue::boolean(empty))
            }
            "get" if args.len() == 1 => {
                let index = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let index = self.coerce(index, &Ty::int_default(), args[0].span)?;
                let index = index.int_value();
                let len = self
                    .builder
                    .build_load(
                        i64_ty,
                        self.builder
                            .build_struct_gep(array_struct, object, 0, "array.len")
                            .expect("array len"),
                        "array.len",
                    )
                    .expect("load array len")
                    .into_int_value();
                let below = self
                    .builder
                    .build_int_compare(IntPredicate::SLT, index, i64_ty.const_zero(), "get.neg")
                    .expect("index lower");
                let above = self
                    .builder
                    .build_int_compare(IntPredicate::SGE, index, len, "get.over")
                    .expect("index upper");
                let out = self
                    .builder
                    .build_or(below, above, "get.out")
                    .expect("index bounds");
                let some_bb = self.append_block("get.some");
                let none_bb = self.append_block("get.none");
                let merge = self.append_block("get.end");
                self.builder
                    .build_conditional_branch(out, none_bb, some_bb)
                    .expect("branch on get");

                self.builder.position_at_end(none_bb);
                let none =
                    self.construct_variant_value(&Ty::Option(Box::new(elem_ty.clone())), 1, &[])?;
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("get none");
                let none_block = none_bb;

                self.builder.position_at_end(some_bb);
                let data = self
                    .builder
                    .build_load(
                        self.ptr_type(),
                        self.builder
                            .build_struct_gep(array_struct, object, 1, "array.data")
                            .expect("array data"),
                        "array.data",
                    )
                    .expect("load array data")
                    .into_pointer_value();
                let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
                let element = unsafe {
                    self.builder
                        .build_gep(elem_llvm, data, &[index], "get.element")
                }
                .expect("element address");
                let loaded = self
                    .builder
                    .build_load(elem_llvm, element, "get.value")
                    .expect("load get element");
                let value = self.materialize_load(&elem_ty, loaded)?;
                let value = self.ensure_owned(value);
                let some = self.construct_variant_value(
                    &Ty::Option(Box::new(elem_ty.clone())),
                    0,
                    &[value],
                )?;
                let some_block = self.builder.get_insert_block().expect("some block");
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("get some");

                self.builder.position_at_end(merge);
                let phi = self
                    .builder
                    .build_phi(self.ptr_type(), "get.result")
                    .expect("get phi");
                phi.add_incoming(&[
                    (&none.pointer() as &dyn BasicValue<'ctx>, none_block),
                    (&some.pointer() as &dyn BasicValue<'ctx>, some_block),
                ]);
                Ok(CValue::owned_composite(
                    Ty::Option(Box::new(elem_ty)),
                    phi.as_basic_value().into_pointer_value(),
                ))
            }
            "push" if args.len() == 1 => {
                let value = self.compile_expr(&args[0], Some(&elem_ty))?;
                let value = self.coerce(value, &elem_ty, args[0].span)?;
                let value = self.ensure_owned(value);
                self.array_push(object, &elem_ty, value)?;
                Ok(CValue::unit())
            }
            "set" if args.len() == 2 => {
                let index = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let index = self.coerce(index, &Ty::int_default(), args[0].span)?;
                let index = index.int_value();
                let value = self.compile_expr(&args[1], Some(&elem_ty))?;
                let value = self.coerce(value, &elem_ty, args[1].span)?;
                let value = self.ensure_owned(value);
                self.ensure_array_unique(object, &elem_ty);
                let data = self
                    .builder
                    .build_load(
                        self.ptr_type(),
                        self.builder
                            .build_struct_gep(array_struct, object, 1, "array.data")
                            .expect("array data"),
                        "array.data",
                    )
                    .expect("load array data")
                    .into_pointer_value();
                let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
                let element = unsafe {
                    self.builder
                        .build_gep(elem_llvm, data, &[index], "set.element")
                }
                .expect("element address");
                self.builder
                    .build_store(element, value.basic())
                    .expect("store set element");
                Ok(CValue::unit())
            }
            "contains" if args.len() == 1 => {
                let value = self.compile_expr(&args[0], Some(&elem_ty))?;
                let value = self.coerce(value, &elem_ty, args[0].span)?;
                let result = match &elem_ty {
                    Ty::Int(ty) => {
                        let widened = if ty.is_signed() {
                            self.builder.build_int_s_extend(
                                value.int_value(),
                                i64_ty,
                                "contains.sext",
                            )
                        } else {
                            self.builder.build_int_z_extend(
                                value.int_value(),
                                i64_ty,
                                "contains.zext",
                            )
                        }
                        .expect("widen contains value");
                        let elem_size = self.value_size_align(&elem_ty).0.max(1) as u64;
                        self.call_runtime_value(
                            "tess_array_contains_int",
                            &[
                                object.into(),
                                widened.into(),
                                i64_ty.const_int(elem_size, false).into(),
                            ],
                        )
                        .expect("array contains int")
                        .into_int_value()
                    }
                    Ty::Bool => {
                        let widened = self
                            .builder
                            .build_int_z_extend(value.int_value(), i64_ty, "contains.bool")
                            .expect("widen bool");
                        self.call_runtime_value(
                            "tess_array_contains_int",
                            &[
                                object.into(),
                                widened.into(),
                                i64_ty.const_int(1, false).into(),
                            ],
                        )
                        .expect("array contains bool")
                        .into_int_value()
                    }
                    Ty::String => {
                        let value = self.ensure_owned(value);
                        let result = self
                            .call_runtime_value(
                                "tess_array_contains_str",
                                &[object.into(), value.basic()],
                            )
                            .expect("array contains string")
                            .into_int_value();
                        self.release_temp(value);
                        result
                    }
                    _ => self
                        .call_runtime_value(
                            "tess_array_contains_ptr",
                            &[object.into(), value.pointer().into()],
                        )
                        .expect("array contains pointer")
                        .into_int_value(),
                };
                Ok(CValue::boolean(self.i32_to_bool(result.into())))
            }
            "slice" if args.len() == 2 => {
                let start = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let start = self.coerce(start, &Ty::int_default(), args[0].span)?;
                let end = self.compile_expr(&args[1], Some(&Ty::int_default()))?;
                let end = self.coerce(end, &Ty::int_default(), args[1].span)?;
                let elem_size = self.value_size_align(&elem_ty).0.max(1) as u64;
                let retain = if elem_ty == Ty::String { 1 } else { 0 };
                let result = self
                    .call_runtime_value(
                        "tess_array_slice",
                        &[
                            object.into(),
                            start.int_value().into(),
                            end.int_value().into(),
                            i64_ty.const_int(elem_size, false).into(),
                            self.context.i32_type().const_int(retain, false).into(),
                        ],
                    )
                    .expect("array slice")
                    .into_pointer_value();
                Ok(CValue::owned_composite(
                    Ty::Array(Box::new(elem_ty)),
                    result,
                ))
            }
            "sort" if args.is_empty() => {
                let (kind, elem_size) = match &elem_ty {
                    Ty::Int(ty) => (
                        if ty.is_signed() { 0 } else { 1 },
                        self.value_size_align(&elem_ty).0.max(1),
                    ),
                    Ty::Bool => (1, 1),
                    Ty::String => (2, 8),
                    other => return unsupported(&format!("sort on `{other}` elements"), span),
                };
                self.ensure_array_unique(object, &elem_ty);
                self.call_runtime_void(
                    "tess_array_sort",
                    &[
                        object.into(),
                        i64_ty.const_int(elem_size, false).into(),
                        self.context.i32_type().const_int(kind, false).into(),
                    ],
                );
                Ok(CValue::unit())
            }
            "pop" if args.is_empty() => {
                let len = self
                    .builder
                    .build_load(
                        i64_ty,
                        self.builder
                            .build_struct_gep(array_struct, object, 0, "array.len")
                            .expect("array len"),
                        "array.len",
                    )
                    .expect("load array len")
                    .into_int_value();
                let empty = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, len, i64_ty.const_zero(), "pop.empty")
                    .expect("pop empty");
                let pop_bb = self.append_block("pop.some");
                let none_bb = self.append_block("pop.none");
                let merge = self.append_block("pop.end");
                self.builder
                    .build_conditional_branch(empty, none_bb, pop_bb)
                    .expect("branch on pop");

                self.builder.position_at_end(none_bb);
                let none =
                    self.construct_variant_value(&Ty::Option(Box::new(elem_ty.clone())), 1, &[])?;
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("pop none");
                let none_block = none_bb;

                self.builder.position_at_end(pop_bb);
                let next = self
                    .builder
                    .build_int_sub(len, i64_ty.const_int(1, false), "pop.next")
                    .expect("pop index");
                let data = self
                    .builder
                    .build_load(
                        self.ptr_type(),
                        self.builder
                            .build_struct_gep(array_struct, object, 1, "array.data")
                            .expect("array data"),
                        "array.data",
                    )
                    .expect("load array data")
                    .into_pointer_value();
                let elem_llvm = self.llvm_value_type_or_i8(&elem_ty);
                let element = unsafe {
                    self.builder
                        .build_gep(elem_llvm, data, &[next], "pop.element")
                }
                .expect("element address");
                let loaded = self
                    .builder
                    .build_load(elem_llvm, element, "pop.value")
                    .expect("load pop element");
                let value = self.materialize_load(&elem_ty, loaded)?;
                let value = self.ensure_owned(value);
                let some = self.construct_variant_value(
                    &Ty::Option(Box::new(elem_ty.clone())),
                    0,
                    &[value],
                )?;
                self.builder
                    .build_store(
                        self.builder
                            .build_struct_gep(array_struct, object, 0, "array.len")
                            .expect("array len"),
                        next,
                    )
                    .expect("store new len");
                let some_block = self.builder.get_insert_block().expect("pop some block");
                self.builder
                    .build_unconditional_branch(merge)
                    .expect("pop some");

                self.builder.position_at_end(merge);
                let phi = self
                    .builder
                    .build_phi(self.ptr_type(), "pop.result")
                    .expect("pop phi");
                phi.add_incoming(&[
                    (&none.pointer() as &dyn BasicValue<'ctx>, none_block),
                    (&some.pointer() as &dyn BasicValue<'ctx>, some_block),
                ]);
                Ok(CValue::owned_composite(
                    Ty::Option(Box::new(elem_ty)),
                    phi.as_basic_value().into_pointer_value(),
                ))
            }
            _ => unsupported(&format!("array method `{method}`"), span),
        }
    }

    fn ensure_array_unique(&mut self, object: PointerValue<'ctx>, elem_ty: &Ty) {
        let elem_size = self.value_size_align(elem_ty).0.max(1);
        let is_string = if *elem_ty == Ty::String { 1 } else { 0 };
        self.call_runtime_void(
            "tess_array_ensure_unique",
            &[
                object.into(),
                self.context.i64_type().const_int(elem_size, false).into(),
                self.context.i32_type().const_int(is_string, false).into(),
            ],
        );
    }

    fn array_push(
        &mut self,
        object: PointerValue<'ctx>,
        elem_ty: &Ty,
        value: CValue<'ctx>,
    ) -> GResult<()> {
        self.ensure_array_unique(object, elem_ty);
        let array_struct = self.array_llvm_ty();
        let i64_ty = self.context.i64_type();
        let len = self
            .builder
            .build_load(
                i64_ty,
                self.builder
                    .build_struct_gep(array_struct, object, 0, "push.len")
                    .expect("array len"),
                "push.len",
            )
            .expect("load push len")
            .into_int_value();
        let old_data = self
            .builder
            .build_load(
                self.ptr_type(),
                self.builder
                    .build_struct_gep(array_struct, object, 1, "push.data")
                    .expect("array data"),
                "push.data",
            )
            .expect("load push data")
            .into_pointer_value();
        let next = self
            .builder
            .build_int_add(len, i64_ty.const_int(1, false), "push.next")
            .expect("push next len");
        let elem_size = self.value_size_align(elem_ty).0.max(1);
        let is_string = if *elem_ty == Ty::String { 1 } else { 0 };
        // Grow by capacity doubling; `reserve` keeps the old buffer alive for
        // shallow-copied composites and copies the live elements into the new
        // one. Repeated `push` therefore amortises to O(1) instead of
        // reallocating an exact-size buffer every time.
        let new_data = self
            .call_runtime_value(
                "tess_array_buf_reserve",
                &[
                    old_data.into(),
                    len.into(),
                    next.into(),
                    i64_ty.const_int(elem_size, false).into(),
                    self.context.i32_type().const_int(is_string, false).into(),
                ],
            )
            .expect("reserve array")
            .into_pointer_value();
        // `reserve` may move the buffer; update the array before writing the
        // element so no stale pointer is used.
        self.builder
            .build_store(
                self.builder
                    .build_struct_gep(array_struct, object, 1, "push.data.store")
                    .expect("array data"),
                new_data,
            )
            .expect("store push data");

        let elem_llvm = self.llvm_value_type_or_i8(elem_ty);
        let element = unsafe {
            self.builder
                .build_gep(elem_llvm, new_data, &[len], "push.element")
        }
        .expect("push element address");
        self.builder
            .build_store(element, value.basic())
            .expect("store push element");
        self.builder
            .build_store(
                self.builder
                    .build_struct_gep(array_struct, object, 0, "push.len.store")
                    .expect("array len"),
                next,
            )
            .expect("store push len");
        Ok(())
    }

    fn compile_option_result_method(
        &mut self,
        receiver: &Expr,
        base: &Ty,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let object = self.compile_expr(receiver, None)?.pointer();
        let i64_ty = self.context.i64_type();
        let tag = self.enum_tag(object, base, "option.tag")?;

        match method {
            "is_some" if matches!(base, Ty::Option(_)) && args.is_empty() => {
                let result = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, tag, i64_ty.const_zero(), "is_some")
                    .expect("is_some");
                Ok(CValue::boolean(result))
            }
            "is_none" if matches!(base, Ty::Option(_)) && args.is_empty() => {
                let result = self
                    .builder
                    .build_int_compare(IntPredicate::NE, tag, i64_ty.const_zero(), "is_none")
                    .expect("is_none");
                Ok(CValue::boolean(result))
            }
            "is_ok" if matches!(base, Ty::Result(_, _)) && args.is_empty() => {
                let result = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, tag, i64_ty.const_zero(), "is_ok")
                    .expect("is_ok");
                Ok(CValue::boolean(result))
            }
            "is_err" if matches!(base, Ty::Result(_, _)) && args.is_empty() => {
                let result = self
                    .builder
                    .build_int_compare(IntPredicate::NE, tag, i64_ty.const_zero(), "is_err")
                    .expect("is_err");
                Ok(CValue::boolean(result))
            }
            "unwrap" if args.is_empty() => {
                let bad_tag = 1u64;
                let is_bad = self
                    .builder
                    .build_int_compare(
                        IntPredicate::EQ,
                        tag,
                        i64_ty.const_int(bad_tag, false),
                        "unwrap.bad",
                    )
                    .expect("unwrap tag");
                let ok_bb = self.append_block("unwrap.ok");
                let panic_bb = self.append_block("unwrap.panic");
                self.builder
                    .build_conditional_branch(is_bad, panic_bb, ok_bb)
                    .expect("branch on unwrap");
                self.builder.position_at_end(panic_bb);
                let message = self.emit_string_literal("unwrap on an empty value");
                self.emit_set_loc(span);
                self.call_runtime_void("tess_panic", &[message.basic()]);
                self.builder.build_unreachable().expect("unreachable");
                self.builder.position_at_end(ok_bb);
                let value = self.enum_field_value(object, base, 0, 0, "unwrap.value");
                Ok(self.ensure_owned(value))
            }
            "unwrap_err" if matches!(base, Ty::Result(_, _)) && args.is_empty() => {
                let is_bad = self
                    .builder
                    .build_int_compare(IntPredicate::NE, tag, i64_ty.const_zero(), "unwrap_err.bad")
                    .expect("unwrap_err tag");
                let ok_bb = self.append_block("unwrap_err.ok");
                let panic_bb = self.append_block("unwrap_err.panic");
                self.builder
                    .build_conditional_branch(is_bad, ok_bb, panic_bb)
                    .expect("branch on unwrap_err");
                self.builder.position_at_end(panic_bb);
                let message = self.emit_string_literal("unwrap_err on ok");
                self.emit_set_loc(span);
                self.call_runtime_void("tess_panic", &[message.basic()]);
                self.builder.build_unreachable().expect("unreachable");
                self.builder.position_at_end(ok_bb);
                let value = self.enum_field_value(object, base, 1, 0, "unwrap_err.value");
                Ok(self.ensure_owned(value))
            }
            _ => unsupported(&format!("method `{method}` on `{base}`"), span),
        }
    }

    fn compile_std_call(&mut self, full: &str, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        match full {
            "std::cli::args" => {
                let value = self
                    .call_runtime_value("tess_cli_args", &[])
                    .expect("cli args")
                    .into_pointer_value();
                Ok(CValue::owned_composite(
                    Ty::Array(Box::new(Ty::String)),
                    value,
                ))
            }
            "std::cli::exit" => {
                let code = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let code = self.coerce(code, &Ty::int_default(), args[0].span)?;
                let narrowed = self
                    .builder
                    .build_int_truncate(code.int_value(), self.context.i32_type(), "exit.code")
                    .expect("narrow exit code");
                self.call_runtime_void("tess_exit", &[narrowed.into()]);
                self.builder.build_unreachable().expect("unreachable");
                Ok(CValue::unit())
            }
            "std::dynlib::open" => self.compile_dynlib_open(args, span),
            "std::dynlib::close" => self.compile_dynlib_close(args, span),
            "std::dynlib::abi_version" => self.compile_dynlib_abi_version(args, span),
            "std::dynlib::info" => self.compile_dynlib_info(args, span),
            "std::dynlib::has_symbol" => self.compile_dynlib_has_symbol(args, span),
            "std::dynlib::last_error" => self.compile_dynlib_last_error(args, span),
            "std::fs::read_text" => self.compile_fs_read_text(args, span),
            "std::fs::write_text" => self.compile_fs_write_text(args, span),
            "std::fs::copy" => self.compile_fs_copy(args, span),
            "std::fs::exists" => {
                let path = self.compile_expr(&args[0], Some(&Ty::String))?;
                let (data, len) = self.string_data_len(&path);
                let exists = self
                    .call_runtime_value("tess_fs_exists", &[data.into(), len.into()])
                    .expect("fs exists");
                self.release_temp(path);
                let nonzero = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        exists.into_int_value(),
                        self.context.i32_type().const_zero(),
                        "exists",
                    )
                    .expect("exists bool");
                Ok(CValue::boolean(nonzero))
            }
            "std::fs::is_dir" => {
                let path = self.compile_expr(&args[0], Some(&Ty::String))?;
                let (data, len) = self.string_data_len(&path);
                let is_dir = self
                    .call_runtime_value("tess_fs_is_dir", &[data.into(), len.into()])
                    .expect("fs is_dir");
                self.release_temp(path);
                let nonzero = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        is_dir.into_int_value(),
                        self.context.i32_type().const_zero(),
                        "is_dir",
                    )
                    .expect("is_dir bool");
                Ok(CValue::boolean(nonzero))
            }
            "std::cli::env" => {
                let name = self.compile_expr(&args[0], Some(&Ty::String))?;
                let name = self.coerce(name, &Ty::String, args[0].span)?;
                let pointer = self
                    .call_runtime_value("tess_cli_env", &[name.basic()])
                    .expect("cli env")
                    .into_pointer_value();
                self.release_temp(name);
                let ty = self.ty_of_span(span)?;
                self.finish_option_string(ty, pointer)
            }
            "std::io::stdin" | "std::io::stdout" | "std::io::stderr" => {
                let result_ty = self.ty_of_span(span)?;
                let handle = match full {
                    "std::io::stdin" => 0u64,
                    "std::io::stdout" => 1,
                    _ => 2,
                };
                let value = self
                    .call_runtime_value(
                        "tess_io_std_handle",
                        &[self.context.i32_type().const_int(handle, false).into()],
                    )
                    .expect("io handle")
                    .into_int_value();
                self.construct_variant_value(&result_ty, 0, &[CValue::int(IntTy::I64, value)])
            }
            "std::io::read_line" => self.compile_io_read_line(span),
            "std::io::write" => {
                let result_ty = self.ty_of_span(span)?;
                let stream = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let stream = self.coerce(stream, &Ty::int_default(), args[0].span)?;
                let text = self.compile_expr(&args[1], Some(&Ty::String))?;
                let text = self.coerce(text, &Ty::String, args[1].span)?;
                let code = self
                    .call_runtime_value("tess_io_write", &[stream.int_value().into(), text.basic()])
                    .expect("io write")
                    .into_int_value();
                self.release_temp(text);
                self.finish_unit_result(result_ty, code, "io.write")
            }
            "std::io::flush" => {
                let result_ty = self.ty_of_span(span)?;
                let stream = self.compile_expr(&args[0], Some(&Ty::int_default()))?;
                let stream = self.coerce(stream, &Ty::int_default(), args[0].span)?;
                let code = self
                    .call_runtime_value("tess_io_flush", &[stream.int_value().into()])
                    .expect("io flush")
                    .into_int_value();
                self.finish_unit_result(result_ty, code, "io.flush")
            }
            "std::fs::remove" => {
                let result_ty = self.ty_of_span(span)?;
                let path = self.compile_expr(&args[0], Some(&Ty::String))?;
                let path = self.coerce(path, &Ty::String, args[0].span)?;
                let (data, len) = self.string_data_len(&path);
                let code = self
                    .call_runtime_value("tess_fs_remove", &[data.into(), len.into()])
                    .expect("fs remove")
                    .into_int_value();
                self.release_temp(path);
                self.finish_unit_result(result_ty, code, "fs.remove")
            }
            "std::fs::list_dir" => self.compile_fs_list_dir(args, span),
            "std::process::run" => self.compile_process_run(args, span),
            "std::process::spawn" => {
                let program = self.compile_expr(&args[0], Some(&Ty::String))?;
                let program = self.coerce(program, &Ty::String, args[0].span)?;
                let (data, len) = self.string_data_len(&program);
                let array_ty = Ty::Array(Box::new(Ty::String));
                let argv = self.compile_expr(&args[1], Some(&array_ty))?;
                let argv = self.coerce(argv, &array_ty, args[1].span)?;
                let value = self
                    .call_runtime_value("tess_proc_spawn", &[data.into(), len.into(), argv.basic()])
                    .expect("proc spawn")
                    .into_int_value();
                self.release_temp(program);
                self.release_temp(argv);
                Ok(CValue::int(IntTy::I64, value))
            }
            "std::process::poll" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let handle = self.compile_expr(&args[0], Some(&handle_ty))?;
                let handle = self.coerce(handle, &handle_ty, args[0].span)?;
                let timeout_value = self.compile_expr(&args[1], Some(&handle_ty))?;
                let timeout_value = self.coerce(timeout_value, &handle_ty, args[1].span)?;
                let i32_ty = self.context.i32_type();
                let timeout = self
                    .builder
                    .build_int_truncate(
                        timeout_value.basic().into_int_value(),
                        i32_ty,
                        "poll.timeout",
                    )
                    .expect("poll timeout");
                let value = self
                    .call_runtime_value("tess_stdio_poll", &[handle.basic(), timeout.into()])
                    .expect("stdio poll")
                    .into_int_value();
                let wide = self
                    .builder
                    .build_int_s_extend(value, self.context.i64_type(), "poll.wide")
                    .expect("poll wide");
                self.release_temp(handle);
                self.release_temp(timeout_value);
                Ok(CValue::int(IntTy::I64, wide))
            }
            "std::process::read" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let handle = self.compile_expr(&args[0], Some(&handle_ty))?;
                let handle = self.coerce(handle, &handle_ty, args[0].span)?;
                let max = self.compile_expr(&args[1], Some(&handle_ty))?;
                let max = self.coerce(max, &handle_ty, args[1].span)?;
                let result = self
                    .call_runtime_value(
                        "tess_proc_read_chunk",
                        &[
                            handle.basic(),
                            max.basic(),
                            self.ptr_type().const_null().into(),
                        ],
                    )
                    .expect("proc read")
                    .into_pointer_value();
                self.release_temp(handle);
                self.release_temp(max);
                Ok(CValue::string(result, true))
            }
            "std::process::write" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let handle = self.compile_expr(&args[0], Some(&handle_ty))?;
                let handle = self.coerce(handle, &handle_ty, args[0].span)?;
                let data = self.compile_expr(&args[1], Some(&Ty::String))?;
                let data = self.coerce(data, &Ty::String, args[1].span)?;
                let code = self
                    .call_runtime_value("tess_proc_write_str", &[handle.basic(), data.basic()])
                    .expect("proc write")
                    .into_int_value();
                let wide = self
                    .builder
                    .build_int_s_extend(code, self.context.i64_type(), "proc.write.wide")
                    .expect("proc write wide");
                self.release_temp(handle);
                self.release_temp(data);
                Ok(CValue::int(IntTy::I64, wide))
            }
            "std::process::wait" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let handle = self.compile_expr(&args[0], Some(&handle_ty))?;
                let handle = self.coerce(handle, &handle_ty, args[0].span)?;
                let code = self
                    .call_runtime_value("tess_proc_wait", &[handle.basic()])
                    .expect("proc wait")
                    .into_int_value();
                self.release_temp(handle);
                Ok(CValue::int(IntTy::I64, code))
            }
            "std::process::close_stdin" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let handle = self.compile_expr(&args[0], Some(&handle_ty))?;
                let handle = self.coerce(handle, &handle_ty, args[0].span)?;
                self.call_runtime_void("tess_proc_close_stdin", &[handle.basic()]);
                self.release_temp(handle);
                Ok(CValue::unit())
            }
            "std::process::stdin_read" => {
                let handle_ty = Ty::Int(IntTy::I64);
                let max = self.compile_expr(&args[0], Some(&handle_ty))?;
                let max = self.coerce(max, &handle_ty, args[0].span)?;
                let result = self
                    .call_runtime_value(
                        "tess_stdin_read_chunk",
                        &[max.basic(), self.ptr_type().const_null().into()],
                    )
                    .expect("stdin read")
                    .into_pointer_value();
                self.release_temp(max);
                Ok(CValue::string(result, true))
            }
            "std::process::stdout_write" => {
                let data = self.compile_expr(&args[0], Some(&Ty::String))?;
                let data = self.coerce(data, &Ty::String, args[0].span)?;
                let code = self
                    .call_runtime_value("tess_stdout_write_str", &[data.basic()])
                    .expect("stdout write")
                    .into_int_value();
                let wide = self
                    .builder
                    .build_int_s_extend(code, self.context.i64_type(), "stdout.write.wide")
                    .expect("stdout write wide");
                self.release_temp(data);
                Ok(CValue::int(IntTy::I64, wide))
            }
            "std::string::byte_slice" => {
                let text = self.compile_expr(&args[0], Some(&Ty::String))?;
                let text = self.coerce(text, &Ty::String, args[0].span)?;
                let index_ty = Ty::Int(IntTy::I64);
                let start = self.compile_expr(&args[1], Some(&index_ty))?;
                let start = self.coerce(start, &index_ty, args[1].span)?;
                let end = self.compile_expr(&args[2], Some(&index_ty))?;
                let end = self.coerce(end, &index_ty, args[2].span)?;
                let result = self
                    .call_runtime_value(
                        "tess_str_byte_slice",
                        &[text.basic(), start.basic(), end.basic()],
                    )
                    .expect("byte slice")
                    .into_pointer_value();
                self.release_temp(text);
                self.release_temp(start);
                self.release_temp(end);
                Ok(CValue::string(result, true))
            }
            "std::string::byte_find" => {
                let text = self.compile_expr(&args[0], Some(&Ty::String))?;
                let text = self.coerce(text, &Ty::String, args[0].span)?;
                let needle = self.compile_expr(&args[1], Some(&Ty::String))?;
                let needle = self.coerce(needle, &Ty::String, args[1].span)?;
                let result = self
                    .call_runtime_value("tess_str_byte_find", &[text.basic(), needle.basic()])
                    .expect("byte find")
                    .into_int_value();
                self.release_temp(text);
                self.release_temp(needle);
                Ok(CValue::int(IntTy::I64, result))
            }
            "std::path::join" => {
                let a = self.compile_expr(&args[0], Some(&Ty::String))?;
                let a = self.coerce(a, &Ty::String, args[0].span)?;
                let b = self.compile_expr(&args[1], Some(&Ty::String))?;
                let b = self.coerce(b, &Ty::String, args[1].span)?;
                let result = self
                    .call_runtime_value("tess_path_join", &[a.basic(), b.basic()])
                    .expect("path join")
                    .into_pointer_value();
                self.release_temp(a);
                self.release_temp(b);
                Ok(CValue::string(result, true))
            }
            "std::path::basename" | "std::path::dirname" => {
                let path = self.compile_expr(&args[0], Some(&Ty::String))?;
                let path = self.coerce(path, &Ty::String, args[0].span)?;
                let runtime = if full == "std::path::basename" {
                    "tess_path_basename"
                } else {
                    "tess_path_dirname"
                };
                let result = self
                    .call_runtime_value(runtime, &[path.basic()])
                    .expect("path part")
                    .into_pointer_value();
                self.release_temp(path);
                Ok(CValue::string(result, true))
            }
            "std::path::extension" => {
                let ty = self.ty_of_span(span)?;
                let path = self.compile_expr(&args[0], Some(&Ty::String))?;
                let path = self.coerce(path, &Ty::String, args[0].span)?;
                let result = self
                    .call_runtime_value("tess_path_extension", &[path.basic()])
                    .expect("path extension")
                    .into_pointer_value();
                self.release_temp(path);
                self.finish_option_string(ty, result)
            }
            _ => unsupported(&format!("standard library function `{full}`"), span),
        }
    }

    fn finish_option_string(
        &mut self,
        ty: Ty,
        pointer: PointerValue<'ctx>,
    ) -> GResult<CValue<'ctx>> {
        let some_bb = self.append_block("option.some");
        let none_bb = self.append_block("option.none");
        let merge = self.append_block("option.end");
        let is_null = self
            .builder
            .build_is_null(pointer, "option.null")
            .expect("null check");
        self.builder
            .build_conditional_branch(is_null, none_bb, some_bb)
            .expect("branch on option");

        self.builder.position_at_end(none_bb);
        let none = self.construct_variant_value(&ty, 1, &[])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("none branch");
        let none_block = none_bb;

        self.builder.position_at_end(some_bb);
        let some = self.construct_variant_value(&ty, 0, &[CValue::string(pointer, true)])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("some branch");
        let some_block = some_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "option.result")
            .expect("option phi");
        phi.add_incoming(&[
            (&none.pointer() as &dyn BasicValue<'ctx>, none_block),
            (&some.pointer() as &dyn BasicValue<'ctx>, some_block),
        ]);
        let inner = match &ty {
            Ty::Option(inner) => (**inner).clone(),
            _ => Ty::String,
        };
        Ok(CValue::owned_composite(
            Ty::Option(Box::new(inner)),
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn finish_pointer_result(
        &mut self,
        result_ty: Ty,
        pointer: PointerValue<'ctx>,
        ok_ty: Ty,
        prefix: &str,
    ) -> GResult<CValue<'ctx>> {
        let ok_bb = self.append_block(&format!("{prefix}.ok"));
        let err_bb = self.append_block(&format!("{prefix}.err"));
        let merge = self.append_block(&format!("{prefix}.end"));
        let is_null = self
            .builder
            .build_is_null(pointer, "result.null")
            .expect("null check");
        self.builder
            .build_conditional_branch(is_null, err_bb, ok_bb)
            .expect("branch on result");

        self.builder.position_at_end(ok_bb);
        let ok = self.construct_variant_value(
            &result_ty,
            0,
            &[CValue::owned_composite(ok_ty, pointer)],
        )?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("ok branch");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_last_error()?;
        let err = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("err branch");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "result.value")
            .expect("result phi");
        phi.add_incoming(&[
            (&ok.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn compile_io_read_line(&mut self, span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let i64_ty = self.context.i64_type();
        let out_len = self.entry_alloca(&Ty::int_default(), "io.line_len");
        let pointer = self
            .call_runtime_value("tess_io_read_line", &[out_len.into()])
            .expect("read line")
            .into_pointer_value();
        let ok_bb = self.append_block("io.line.ok");
        let err_bb = self.append_block("io.line.err");
        let merge = self.append_block("io.line.end");
        let is_null = self
            .builder
            .build_is_null(pointer, "io.line.null")
            .expect("null check");
        self.builder
            .build_conditional_branch(is_null, err_bb, ok_bb)
            .expect("branch on read line");

        self.builder.position_at_end(ok_bb);
        let length = self
            .builder
            .build_load(i64_ty, out_len, "io.line.len")
            .expect("load line len");
        let text = self
            .call_runtime_value("tess_str_new", &[pointer.into(), length])
            .expect("line string")
            .into_pointer_value();
        self.call_runtime_void("tess_free", &[pointer.into()]);
        let ok = self.construct_variant_value(&result_ty, 0, &[CValue::string(text, true)])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("line ok");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_last_error()?;
        let err = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("line err");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "io.line.result")
            .expect("line phi");
        phi.add_incoming(&[
            (&ok.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn compile_fs_list_dir(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let path = self.compile_expr(&args[0], Some(&Ty::String))?;
        let path = self.coerce(path, &Ty::String, args[0].span)?;
        let (data, len) = self.string_data_len(&path);
        let pointer = self
            .call_runtime_value("tess_fs_list_dir", &[data.into(), len.into()])
            .expect("fs list_dir")
            .into_pointer_value();
        self.release_temp(path);
        self.finish_pointer_result(
            result_ty,
            pointer,
            Ty::Array(Box::new(Ty::String)),
            "fs.list",
        )
    }

    fn compile_process_run(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let program = self.compile_expr(&args[0], Some(&Ty::String))?;
        let program = self.coerce(program, &Ty::String, args[0].span)?;
        let (program_data, program_len) = self.string_data_len(&program);
        let arg_ty = self.ty_of(&args[1])?;
        let args_value = self.compile_expr(&args[1], Some(&arg_ty))?;
        let array_ptr = args_value.pointer();
        let pointer = self
            .call_runtime_value(
                "tess_process_run",
                &[program_data.into(), program_len.into(), array_ptr.into()],
            )
            .expect("process run")
            .into_pointer_value();
        self.release_temp(program);

        let ok_bb = self.append_block("process.ok");
        let err_bb = self.append_block("process.err");
        let merge = self.append_block("process.end");
        let is_null = self
            .builder
            .build_is_null(pointer, "process.null")
            .expect("null check");
        self.builder
            .build_conditional_branch(is_null, err_bb, ok_bb)
            .expect("branch on process");

        self.builder.position_at_end(ok_bb);
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.ptr_type();
        let raw_ty = self
            .context
            .struct_type(&[i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false);
        let code_ptr = self
            .builder
            .build_struct_gep(raw_ty, pointer, 0, "process.code")
            .expect("process code");
        let code = self
            .builder
            .build_load(i64_ty, code_ptr, "process.code")
            .expect("load process code")
            .into_int_value();
        let out_ptr = self
            .builder
            .build_struct_gep(raw_ty, pointer, 1, "process.out")
            .expect("process out");
        let out = self
            .builder
            .build_load(ptr_ty, out_ptr, "process.out")
            .expect("load process out")
            .into_pointer_value();
        let err_ptr = self
            .builder
            .build_struct_gep(raw_ty, pointer, 2, "process.err")
            .expect("process err");
        let err = self
            .builder
            .build_load(ptr_ty, err_ptr, "process.err")
            .expect("load process err")
            .into_pointer_value();
        self.call_runtime_void("tess_free", &[pointer.into()]);
        let output = self.construct_output(code, out, err)?;
        let ok = self.construct_variant_value(&result_ty, 0, &[output])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("process ok");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_last_error()?;
        let err_value = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("process err");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "process.result")
            .expect("process phi");
        phi.add_incoming(&[
            (&ok.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err_value.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn construct_output(
        &mut self,
        code: IntValue<'ctx>,
        out: PointerValue<'ctx>,
        err: PointerValue<'ctx>,
    ) -> GResult<CValue<'ctx>> {
        let ty = Ty::Struct("Output".to_string(), vec![]);
        let inst = self.struct_inst(&ty)?;
        let struct_ty = self.struct_llvm_ty(&ty, &inst);
        let size = self.struct_inst_size(&inst);
        let pointer = self.alloc_object(size);
        let fields = [
            ("code", CValue::int(IntTy::I64, code)),
            ("stdout", CValue::string(out, false)),
            ("stderr", CValue::string(err, false)),
        ];
        for (name, value) in fields {
            let index = inst
                .fields
                .iter()
                .position(|field| field.name == name)
                .unwrap_or(0) as u32;
            let field_ty = inst.fields[index as usize].ty.clone();
            let stored = self.stored_value(&field_ty, value);
            let field_ptr = self
                .builder
                .build_struct_gep(struct_ty, pointer, index, "output.field")
                .expect("output field");
            self.builder
                .build_store(field_ptr, stored)
                .expect("store output field");
        }
        Ok(CValue::owned_composite(ty, pointer))
    }

    fn compile_fs_read_text(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let path = self.compile_expr(&args[0], Some(&Ty::String))?;
        let (data, len) = self.string_data_len(&path);
        let i64_ty = self.context.i64_type();
        let out_len = self.entry_alloca(&Ty::int_default(), "fs.out_len");
        let pointer = self
            .call_runtime_value(
                "tess_fs_read_text",
                &[data.into(), len.into(), out_len.into()],
            )
            .expect("fs read")
            .into_pointer_value();
        self.release_temp(path);

        let ok_bb = self.append_block("fs.read.ok");
        let err_bb = self.append_block("fs.read.err");
        let merge = self.append_block("fs.read.end");
        let is_null = self
            .builder
            .build_is_null(pointer, "fs.null")
            .expect("null check");
        self.builder
            .build_conditional_branch(is_null, err_bb, ok_bb)
            .expect("branch on read");

        self.builder.position_at_end(ok_bb);
        let length = self
            .builder
            .build_load(i64_ty, out_len, "fs.len")
            .expect("load read len");
        let text = self
            .call_runtime_value("tess_str_new", &[pointer.into(), length])
            .expect("create string")
            .into_pointer_value();
        self.call_runtime_void("tess_free", &[pointer.into()]);
        let ok_value =
            self.construct_variant_value(&result_ty, 0, &[CValue::string(text, true)])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("read ok");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_last_error()?;
        let err_value = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("read err");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "fs.read.result")
            .expect("read phi");
        phi.add_incoming(&[
            (&ok_value.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err_value.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn compile_fs_write_text(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let path = self.compile_expr(&args[0], Some(&Ty::String))?;
        let text = self.compile_expr(&args[1], Some(&Ty::String))?;
        let (path_data, path_len) = self.string_data_len(&path);
        let (text_data, text_len) = self.string_data_len(&text);
        let code = self
            .call_runtime_value(
                "tess_fs_write_text",
                &[
                    path_data.into(),
                    path_len.into(),
                    text_data.into(),
                    text_len.into(),
                ],
            )
            .expect("fs write")
            .into_int_value();
        self.release_temp(path);
        self.release_temp(text);
        self.finish_unit_result(result_ty, code, "fs.write")
    }

    fn compile_fs_copy(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let from = self.compile_expr(&args[0], Some(&Ty::String))?;
        let to = self.compile_expr(&args[1], Some(&Ty::String))?;
        let (from_data, from_len) = self.string_data_len(&from);
        let (to_data, to_len) = self.string_data_len(&to);
        let code = self
            .call_runtime_value(
                "tess_fs_copy",
                &[
                    from_data.into(),
                    from_len.into(),
                    to_data.into(),
                    to_len.into(),
                ],
            )
            .expect("fs copy")
            .into_int_value();
        self.release_temp(from);
        self.release_temp(to);
        self.finish_unit_result(result_ty, code, "fs.copy")
    }

    fn finish_unit_result(
        &mut self,
        result_ty: Ty,
        code: IntValue<'ctx>,
        prefix: &str,
    ) -> GResult<CValue<'ctx>> {
        let is_ok = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                code,
                self.context.i32_type().const_zero(),
                "fs.ok",
            )
            .expect("compare fs result");
        let ok_bb = self.append_block(&format!("{prefix}.ok"));
        let err_bb = self.append_block(&format!("{prefix}.err"));
        let merge = self.append_block(&format!("{prefix}.end"));
        self.builder
            .build_conditional_branch(is_ok, ok_bb, err_bb)
            .expect("branch on fs result");

        self.builder.position_at_end(ok_bb);
        let unit = CValue::unit();
        let ok_value = self.construct_variant_value(&result_ty, 0, &[unit])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("fs ok");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_last_error()?;
        let err_value = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("fs err");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "fs.result")
            .expect("fs phi");
        phi.add_incoming(&[
            (&ok_value.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err_value.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn string_data_len(&mut self, value: &CValue<'ctx>) -> (PointerValue<'ctx>, IntValue<'ctx>) {
        let data = self
            .call_runtime_value("tess_str_data", &[value.basic()])
            .expect("string data")
            .into_pointer_value();
        let len = self
            .call_runtime_value("tess_str_len", &[value.basic()])
            .expect("string len")
            .into_int_value();
        (data, len)
    }

    fn construct_last_error(&mut self) -> GResult<CValue<'ctx>> {
        self.construct_error_with_code(1)
    }

    fn construct_error_with_code(&mut self, code: i64) -> GResult<CValue<'ctx>> {
        let pointer = self
            .call_runtime_value("tess_last_error", &[])
            .expect("last error")
            .into_pointer_value();
        let len = self
            .call_runtime_value("tess_cstr_len", &[pointer.into()])
            .expect("error len")
            .into_int_value();
        let message = self
            .call_runtime_value("tess_str_new", &[pointer.into(), len.into()])
            .expect("error string");
        self.construct_error(code, CValue::string(message.into_pointer_value(), true))
    }

    /// Build a `Result<T, Error>` value from a bad-condition flag. `ok` is
    /// evaluated in the success block; the error block constructs
    /// `Error { code, message: tess_last_error() }`.
    fn finish_result<F>(
        &mut self,
        result_ty: Ty,
        is_bad: IntValue<'ctx>,
        code: i64,
        ok: F,
    ) -> GResult<CValue<'ctx>>
    where
        F: FnOnce(&mut Self) -> GResult<CValue<'ctx>>,
    {
        let ok_bb = self.append_block("dynlib.ok");
        let err_bb = self.append_block("dynlib.err");
        let merge = self.append_block("dynlib.end");
        self.builder
            .build_conditional_branch(is_bad, err_bb, ok_bb)
            .expect("branch on dynlib result");

        self.builder.position_at_end(ok_bb);
        let ok_value = ok(self)?;
        let ok_value = self.construct_variant_value(&result_ty, 0, &[ok_value])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("dynlib ok");
        let ok_block = ok_bb;

        self.builder.position_at_end(err_bb);
        let error = self.construct_error_with_code(code)?;
        let err_value = self.construct_variant_value(&result_ty, 1, &[error])?;
        self.builder
            .build_unconditional_branch(merge)
            .expect("dynlib err");
        let err_block = err_bb;

        self.builder.position_at_end(merge);
        let phi = self
            .builder
            .build_phi(self.ptr_type(), "dynlib.result")
            .expect("dynlib phi");
        phi.add_incoming(&[
            (&ok_value.pointer() as &dyn BasicValue<'ctx>, ok_block),
            (&err_value.pointer() as &dyn BasicValue<'ctx>, err_block),
        ]);
        Ok(CValue::owned_composite(
            result_ty,
            phi.as_basic_value().into_pointer_value(),
        ))
    }

    fn compile_dynlib_open(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let path = self.compile_expr(&args[0], Some(&Ty::String))?;
        let (data, len) = self.string_data_len(&path);
        let module = self
            .call_runtime_value("tess_dynlib_open", &[data.into(), len.into()])
            .expect("dynlib open")
            .into_pointer_value();
        self.release_temp(path);
        let is_null = self
            .builder
            .build_is_null(module, "dynlib.null")
            .expect("null check");
        self.finish_result(result_ty, is_null, 1101, |_this| {
            Ok(CValue::owned_composite(
                Ty::Struct("Module".to_string(), vec![]),
                module,
            ))
        })
    }

    fn compile_dynlib_close(&mut self, args: &[Expr], _span: Span) -> GResult<CValue<'ctx>> {
        let module = self.compile_expr(&args[0], None)?;
        self.call_runtime_void("tess_dynlib_close", &[module.basic()]);
        Ok(CValue::unit())
    }

    fn compile_dynlib_abi_version(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let module = self.compile_expr(&args[0], None)?;
        let value = self
            .call_runtime_value("tess_dynlib_abi_version", &[module.basic()])
            .expect("dynlib abi version")
            .into_int_value();
        let is_bad = self
            .builder
            .build_int_compare(
                IntPredicate::SLT,
                value,
                self.context.i64_type().const_zero(),
                "dynlib.version.bad",
            )
            .expect("version check");
        self.finish_result(result_ty, is_bad, 1103, |_this| {
            Ok(CValue::int(crate::ty::IntTy::I64, value))
        })
    }

    fn compile_dynlib_info(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let module = self.compile_expr(&args[0], None)?;
        let out_len = self.entry_alloca(&Ty::int_default(), "dynlib.out_len");
        let pointer = self
            .call_runtime_value("tess_dynlib_info", &[module.basic(), out_len.into()])
            .expect("dynlib info")
            .into_pointer_value();
        let is_null = self
            .builder
            .build_is_null(pointer, "dynlib.info.null")
            .expect("info null check");
        self.finish_result(result_ty, is_null, 1103, |this| {
            let length = this
                .builder
                .build_load(this.context.i64_type(), out_len, "dynlib.info.len")
                .expect("load info len")
                .into_int_value();
            let text = this
                .call_runtime_value("tess_str_new", &[pointer.into(), length.into()])
                .expect("info string")
                .into_pointer_value();
            this.call_runtime_void("tess_free", &[pointer.into()]);
            Ok(CValue::string(text, true))
        })
    }

    fn compile_dynlib_has_symbol(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let result_ty = self.ty_of_span(span)?;
        let module = self.compile_expr(&args[0], None)?;
        let name = self.compile_expr(&args[1], Some(&Ty::String))?;
        let (data, len) = self.string_data_len(&name);
        let value = self
            .call_runtime_value(
                "tess_dynlib_has_symbol",
                &[module.basic(), data.into(), len.into()],
            )
            .expect("dynlib has symbol")
            .into_int_value();
        self.release_temp(name);
        let is_bad = self
            .builder
            .build_int_compare(
                IntPredicate::SLT,
                value,
                self.context.i32_type().const_zero(),
                "dynlib.symbol.bad",
            )
            .expect("symbol check");
        self.finish_result(result_ty, is_bad, 1103, |this| {
            let found = this.i32_to_bool(value.into());
            Ok(CValue::boolean(found))
        })
    }

    fn compile_dynlib_last_error(&mut self, args: &[Expr], _span: Span) -> GResult<CValue<'ctx>> {
        let module = self.compile_expr(&args[0], None)?;
        let out_len = self.entry_alloca(&Ty::int_default(), "dynlib.err_len");
        let pointer = self
            .call_runtime_value("tess_dynlib_last_error", &[module.basic(), out_len.into()])
            .expect("dynlib last error")
            .into_pointer_value();
        let length = self
            .builder
            .build_load(self.context.i64_type(), out_len, "dynlib.err.len")
            .expect("load error len")
            .into_int_value();
        let text = self
            .call_runtime_value("tess_str_new", &[pointer.into(), length.into()])
            .expect("dynlib error string")
            .into_pointer_value();
        self.call_runtime_void("tess_free", &[pointer.into()]);
        Ok(CValue::string(text, true))
    }

    fn construct_error(&mut self, code: i64, message: CValue<'ctx>) -> GResult<CValue<'ctx>> {
        let ty = Ty::Struct("Error".to_string(), vec![]);
        let inst = self.struct_inst(&ty)?;
        let struct_ty = self.struct_llvm_ty(&ty, &inst);
        let size = self.struct_inst_size(&inst);
        let pointer = self.alloc_object(size);
        let code_ptr = self
            .builder
            .build_struct_gep(struct_ty, pointer, 0, "error.code")
            .expect("error code");
        self.builder
            .build_store(
                code_ptr,
                self.context.i64_type().const_int(code as u64, true),
            )
            .expect("store error code");
        let message = self.ensure_owned(message);
        let message_ptr = self
            .builder
            .build_struct_gep(struct_ty, pointer, 1, "error.message")
            .expect("error message");
        self.builder
            .build_store(message_ptr, message.basic())
            .expect("store error message");
        Ok(CValue::owned_composite(ty, pointer))
    }

    // ------------------------------------------------------------------
    // Type resolution
    // ------------------------------------------------------------------

    fn ty_of(&self, expr: &Expr) -> GResult<Ty> {
        let ty = self.table.get(expr).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                "missing type information for expression",
                expr.span,
            )
        })?;
        Ok(subst_ty(&ty, &self.subst))
    }

    fn ty_of_span(&self, span: Span) -> GResult<Ty> {
        let ty = self.table.get_span(span).ok_or_else(|| {
            Diagnostic::error("E4008", "missing type information for expression", span)
        })?;
        Ok(subst_ty(&ty, &self.subst))
    }

    fn auto_deref_ty(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Ref { inner, .. } => (**inner).clone(),
            other => other.clone(),
        }
    }

    fn resolve_type(&self, ty: &TypeExpr) -> GResult<Ty> {
        let self_ty = self.self_ty.clone();
        self.resolve_type_with(ty, &self.subst, self_ty.as_ref())
    }

    fn resolve_type_with(
        &self,
        ty: &TypeExpr,
        subst: &HashMap<String, Ty>,
        self_ty: Option<&Ty>,
    ) -> GResult<Ty> {
        match &ty.kind {
            TypeExprKind::Unit => Ok(Ty::Unit),
            TypeExprKind::Option(inner) => Ok(Ty::Option(Box::new(
                self.resolve_type_with(inner, subst, self_ty)?,
            ))),
            TypeExprKind::Ref { mutable, ty: inner } => Ok(Ty::Ref {
                mutable: *mutable,
                inner: Box::new(self.resolve_type_with(inner, subst, self_ty)?),
            }),
            TypeExprKind::Array { elem, len } => {
                let elem = self.resolve_type_with(elem, subst, self_ty)?;
                match len.as_deref().and_then(|expr| match &expr.kind {
                    ExprKind::Int(raw) => parse_int_literal(raw).map(|(value, _)| value as usize),
                    _ => None,
                }) {
                    Some(len) => Ok(Ty::ArrayN(Box::new(elem), len)),
                    None => Ok(Ty::Array(Box::new(elem))),
                }
            }
            TypeExprKind::Fn { params, ret } => {
                let params = params
                    .iter()
                    .map(|param| self.resolve_type_with(param, subst, self_ty))
                    .collect::<GResult<Vec<_>>>()?;
                let ret = self.resolve_type_with(ret, subst, self_ty)?;
                Ok(Ty::Fn(params, Box::new(ret)))
            }
            TypeExprKind::Path { path, args } => {
                let name = path
                    .last()
                    .map(|segment| segment.name.as_str())
                    .unwrap_or("");
                if args.is_empty() {
                    if name == "Self" {
                        if let Some(self_ty) = self_ty {
                            return Ok(self_ty.clone());
                        }
                    }
                    if let Some(mapped) = subst.get(name) {
                        return Ok(mapped.clone());
                    }
                }
                let args = args
                    .iter()
                    .map(|arg| self.resolve_type_with(arg, subst, self_ty))
                    .collect::<GResult<Vec<_>>>()?;
                match name {
                    "Unit" => Ok(Ty::Unit),
                    "Bool" => Ok(Ty::Bool),
                    "Char" => Ok(Ty::Char),
                    "String" => Ok(Ty::String),
                    "Int" => Ok(Ty::Int(IntTy::I64)),
                    "Float32" => Ok(Ty::Float(FloatTy::F32)),
                    "Float64" => Ok(Ty::Float(FloatTy::F64)),
                    "Option" if args.len() == 1 => Ok(Ty::Option(Box::new(args[0].clone()))),
                    "Result" if args.len() == 2 => Ok(Ty::Result(
                        Box::new(args[0].clone()),
                        Box::new(args[1].clone()),
                    )),
                    _ => {
                        if let Some(int) = IntTy::from_name(name) {
                            return Ok(Ty::Int(int));
                        }
                        if let Some(alias) = self.aliases.get(name) {
                            return self.resolve_type_with(&alias.ty, subst, self_ty);
                        }
                        if self.structs.contains_key(name) || name == "Error" || name == "Output" {
                            return Ok(Ty::Struct(name.to_string(), args));
                        }
                        if self.enums.contains_key(name) {
                            return Ok(Ty::Enum(name.to_string(), args));
                        }
                        error_at("E3004", format!("unknown type `{name}`"), ty.span)
                    }
                }
            }
            TypeExprKind::Error => Ok(Ty::Error),
        }
    }

    fn struct_inst(&self, ty: &Ty) -> GResult<StructInst> {
        let Ty::Struct(name, args) = ty else {
            return error_at("E4001", format!("`{ty}` is not a struct"), Span::default());
        };
        if name == "Error" {
            return Ok(StructInst {
                fields: vec![
                    FieldInst {
                        name: "code".to_string(),
                        ty: Ty::int_default(),
                        default: None,
                    },
                    FieldInst {
                        name: "message".to_string(),
                        ty: Ty::String,
                        default: None,
                    },
                ],
            });
        }
        if name == "Output" {
            return Ok(StructInst {
                fields: vec![
                    FieldInst {
                        name: "code".to_string(),
                        ty: Ty::int_default(),
                        default: None,
                    },
                    FieldInst {
                        name: "stdout".to_string(),
                        ty: Ty::String,
                        default: None,
                    },
                    FieldInst {
                        name: "stderr".to_string(),
                        ty: Ty::String,
                        default: None,
                    },
                ],
            });
        }
        let Some(decl) = self.structs.get(name).copied() else {
            return error_at("E3004", format!("unknown struct `{name}`"), Span::default());
        };
        let generics = generics_of(decl.generics.as_ref());
        let mut subst = HashMap::new();
        for (generic, arg) in generics.iter().zip(args.iter()) {
            subst.insert(generic.clone(), arg.clone());
        }
        let mut fields = Vec::new();
        for field in &decl.fields {
            let field_ty = self.resolve_type_with(&field.ty, &subst, None)?;
            fields.push(FieldInst {
                name: field.name.name.clone(),
                ty: field_ty,
                default: field.default.clone(),
            });
        }
        Ok(StructInst { fields })
    }

    fn enum_inst(&self, ty: &Ty) -> GResult<EnumInst> {
        match ty {
            Ty::Option(inner) => Ok(EnumInst {
                variants: vec![
                    VariantInst {
                        name: "some".to_string(),
                        fields: vec![(**inner).clone()],
                    },
                    VariantInst {
                        name: "none".to_string(),
                        fields: vec![],
                    },
                ],
            }),
            Ty::Result(ok, err) => Ok(EnumInst {
                variants: vec![
                    VariantInst {
                        name: "ok".to_string(),
                        fields: vec![(**ok).clone()],
                    },
                    VariantInst {
                        name: "err".to_string(),
                        fields: vec![(**err).clone()],
                    },
                ],
            }),
            Ty::Enum(name, args) => {
                let Some(decl) = self.enums.get(name).copied() else {
                    return error_at("E3004", format!("unknown enum `{name}`"), Span::default());
                };
                let generics = generics_of(decl.generics.as_ref());
                let mut subst = HashMap::new();
                for (generic, arg) in generics.iter().zip(args.iter()) {
                    subst.insert(generic.clone(), arg.clone());
                }
                let mut variants = Vec::new();
                for variant in &decl.variants {
                    let fields = variant
                        .payload
                        .iter()
                        .map(|payload| self.resolve_type_with(payload, &subst, None))
                        .collect::<GResult<Vec<_>>>()?;
                    variants.push(VariantInst {
                        name: variant.name.name.clone(),
                        fields,
                    });
                }
                Ok(EnumInst { variants })
            }
            other => error_at(
                "E4001",
                format!("`{other}` is not an enum"),
                Span::default(),
            ),
        }
    }

    fn variant_lookup(&self, ty: &Ty, name: &str) -> Option<(usize, Vec<Ty>)> {
        let inst = self.enum_inst(ty).ok()?;
        inst.variants
            .iter()
            .enumerate()
            .find(|(_, variant)| variant.name == name)
            .map(|(index, variant)| (index, variant.fields.clone()))
    }

    fn llvm_value_type(&self, ty: &Ty) -> Option<BasicTypeEnum<'ctx>> {
        Some(match ty {
            Ty::Unit => return None,
            Ty::Bool => self.context.bool_type().as_basic_type_enum(),
            Ty::Char => self.context.i32_type().as_basic_type_enum(),
            Ty::Int(int) => self.int_type(*int).as_basic_type_enum(),
            Ty::Float(FloatTy::F32) => self.context.f32_type().as_basic_type_enum(),
            Ty::Float(FloatTy::F64) => self.context.f64_type().as_basic_type_enum(),
            Ty::String
            | Ty::Ref { .. }
            | Ty::Fn(_, _)
            | Ty::Struct(_, _)
            | Ty::Enum(_, _)
            | Ty::Option(_)
            | Ty::Result(_, _)
            | Ty::Array(_)
            | Ty::ArrayN(_, _) => self.ptr_type().as_basic_type_enum(),
            Ty::Generic(_) | Ty::Var(_) | Ty::Error => return None,
        })
    }

    fn llvm_value_type_or_i8(&self, ty: &Ty) -> BasicTypeEnum<'ctx> {
        self.llvm_value_type(ty)
            .unwrap_or_else(|| self.context.i8_type().as_basic_type_enum())
    }

    fn struct_llvm_ty(&self, _ty: &Ty, inst: &StructInst) -> StructType<'ctx> {
        let fields: Vec<BasicTypeEnum<'ctx>> = inst
            .fields
            .iter()
            .map(|field| self.llvm_value_type_or_i8(&field.ty))
            .collect();
        self.context.struct_type(&fields, false)
    }

    fn payload_struct_ty(&self, fields: &[Ty]) -> StructType<'ctx> {
        let types: Vec<BasicTypeEnum<'ctx>> = fields
            .iter()
            .map(|ty| self.llvm_value_type_or_i8(ty))
            .collect();
        self.context.struct_type(&types, false)
    }

    /// ABI size and alignment for x86_64/aarch64. LLVM lowers `size_of()` to a
    /// constant expression, so the generator computes layout itself.
    fn value_size_align(&self, ty: &Ty) -> (u64, u64) {
        match ty {
            Ty::Unit => (0, 1),
            Ty::Bool => (1, 1),
            Ty::Char => (4, 4),
            Ty::Int(int) => {
                let size = (int_bits(*int) / 8) as u64;
                (size, size.max(1))
            }
            Ty::Float(FloatTy::F32) => (4, 4),
            Ty::Float(FloatTy::F64) => (8, 8),
            _ => (8, 8),
        }
    }

    fn struct_layout_size(&self, fields: &[Ty]) -> u64 {
        let mut offset = 0u64;
        let mut alignment = 1u64;
        for field in fields {
            let (size, align) = self.value_size_align(field);
            let align = align.max(1);
            offset = align_up(offset, align);
            offset += size;
            alignment = alignment.max(align);
        }
        align_up(offset, alignment)
    }

    fn struct_inst_size(&self, inst: &StructInst) -> u64 {
        let fields: Vec<Ty> = inst.fields.iter().map(|field| field.ty.clone()).collect();
        self.struct_layout_size(&fields)
    }

    fn payload_size(&self, fields: &[Ty]) -> u64 {
        self.struct_layout_size(fields)
    }

    fn enum_size(&self, inst: &EnumInst) -> u64 {
        8 + 8 * u64::from(self.enum_payload_words(inst))
    }

    fn object_size(&self, ty: &Ty) -> u64 {
        match ty {
            Ty::Struct(_, _) => self
                .struct_inst(ty)
                .map(|inst| self.struct_inst_size(&inst))
                .unwrap_or(8),
            Ty::Enum(_, _) | Ty::Option(_) | Ty::Result(_, _) => self
                .enum_inst(ty)
                .map(|inst| self.enum_size(&inst))
                .unwrap_or(16),
            Ty::Array(_) | Ty::ArrayN(_, _) => 16,
            _ => 8,
        }
    }

    fn enum_payload_words(&self, inst: &EnumInst) -> u32 {
        let max = inst
            .variants
            .iter()
            .map(|variant| self.payload_size(&variant.fields))
            .max()
            .unwrap_or(0);
        max.div_ceil(8).max(1) as u32
    }

    fn enum_llvm_ty(&self, inst: &EnumInst) -> StructType<'ctx> {
        let words = self.enum_payload_words(inst);
        let payload = self.context.i64_type().array_type(words);
        self.context.struct_type(
            &[
                self.context.i64_type().as_basic_type_enum(),
                payload.as_basic_type_enum(),
            ],
            false,
        )
    }

    fn array_llvm_ty(&self) -> StructType<'ctx> {
        self.context.struct_type(
            &[
                self.context.i64_type().as_basic_type_enum(),
                self.ptr_type().as_basic_type_enum(),
            ],
            false,
        )
    }

    fn named_type(&self, name: &str) -> Ty {
        if self.enums.contains_key(name) {
            Ty::Enum(name.to_string(), vec![])
        } else {
            Ty::Struct(name.to_string(), vec![])
        }
    }

    // ------------------------------------------------------------------
    // Aggregate construction / access
    // ------------------------------------------------------------------

    fn construct_variant_value(
        &mut self,
        ty: &Ty,
        tag: usize,
        fields: &[CValue<'ctx>],
    ) -> GResult<CValue<'ctx>> {
        let inst = self.enum_inst(ty)?;
        let enum_ty = self.enum_llvm_ty(&inst);
        let size = self.enum_size(&inst);
        let pointer = self.alloc_object(size);

        let tag_ptr = self
            .builder
            .build_struct_gep(enum_ty, pointer, 0, "enum.tag")
            .expect("enum tag field");
        self.builder
            .build_store(
                tag_ptr,
                self.context.i64_type().const_int(tag as u64, false),
            )
            .expect("store enum tag");

        let Some(variant) = inst.variants.get(tag) else {
            return error_at(
                "E3001",
                format!("variant index {tag} is out of range"),
                Span::default(),
            );
        };
        if variant.fields.is_empty() {
            return Ok(CValue::owned_composite(ty.clone(), pointer));
        }
        let payload_ty = self.payload_struct_ty(&variant.fields);
        let payload_ptr = self
            .builder
            .build_struct_gep(enum_ty, pointer, 1, "enum.payload")
            .expect("enum payload");
        for (index, (field, value)) in variant.fields.iter().zip(fields.iter()).enumerate() {
            let value = self.coerce(value.clone(), field, Span::default())?;
            let value = self.ensure_owned(value);
            let stored = self.stored_value(field, value);
            let field_ptr = self
                .builder
                .build_struct_gep(payload_ty, payload_ptr, index as u32, "enum.field")
                .expect("enum field");
            self.builder
                .build_store(field_ptr, stored)
                .expect("store enum field");
        }
        Ok(CValue::owned_composite(ty.clone(), pointer))
    }

    fn enum_tag(
        &mut self,
        object: PointerValue<'ctx>,
        ty: &Ty,
        name: &str,
    ) -> GResult<IntValue<'ctx>> {
        let inst = self.enum_inst(ty)?;
        let enum_ty = self.enum_llvm_ty(&inst);
        let tag_ptr = self
            .builder
            .build_struct_gep(enum_ty, object, 0, name)
            .expect("enum tag");
        Ok(self
            .builder
            .build_load(self.context.i64_type(), tag_ptr, name)
            .expect("load enum tag")
            .into_int_value())
    }

    fn enum_field_value(
        &mut self,
        object: PointerValue<'ctx>,
        ty: &Ty,
        variant: usize,
        field: usize,
        name: &str,
    ) -> CValue<'ctx> {
        let inst = self.enum_inst(ty).expect("enum instance");
        let enum_ty = self.enum_llvm_ty(&inst);
        let variant_inst = &inst.variants[variant];
        let field_ty = variant_inst.fields[field].clone();
        let payload_ty = self.payload_struct_ty(&variant_inst.fields);
        let payload = self
            .builder
            .build_struct_gep(enum_ty, object, 1, "enum.payload")
            .expect("enum payload");
        let field_ptr = self
            .builder
            .build_struct_gep(payload_ty, payload, field as u32, name)
            .expect("enum field");
        let loaded = self
            .builder
            .build_load(self.llvm_value_type_or_i8(&field_ty), field_ptr, name)
            .expect("load enum field");
        CValue::raw(field_ty, loaded)
    }

    fn resolve_path(
        &mut self,
        root: &CValue<'ctx>,
        root_ty: &Ty,
        path: &[(usize, usize)],
    ) -> GResult<CValue<'ctx>> {
        let mut current = CValue::raw(root_ty.clone(), root.basic());
        for (variant, field) in path {
            let value = self.enum_field_value(
                current.pointer(),
                &current.ty,
                *variant,
                *field,
                "pattern.field",
            );
            current = value;
        }
        Ok(current)
    }

    fn object_pointer(&mut self, expr: &Expr) -> GResult<PointerValue<'ctx>> {
        let ty = self.ty_of(expr)?;
        let value = self.compile_expr(expr, None)?;
        match &ty {
            Ty::Ref { inner, .. } if is_composite(inner) => Ok(value.pointer()),
            Ty::Struct(_, _) | Ty::Enum(_, _) | Ty::Array(_) | Ty::ArrayN(_, _) => {
                Ok(value.pointer())
            }
            _ => error_at("E4008", "expected an aggregate value", expr.span),
        }
    }

    fn alloc_object(&mut self, size: u64) -> PointerValue<'ctx> {
        let size_value = self.context.i64_type().const_int(size, false);
        self.call_runtime_value("tess_alloc", &[size_value.into()])
            .expect("allocate object")
            .into_pointer_value()
    }

    fn alloc_array(&mut self, elem_ty: &Ty, len: u64) -> PointerValue<'ctx> {
        let array_ty = self.array_llvm_ty();
        let object = self.alloc_object(16);
        let i64_ty = self.context.i64_type();
        let len_value = i64_ty.const_int(len, false);
        self.builder
            .build_store(
                self.builder
                    .build_struct_gep(array_ty, object, 0, "array.len")
                    .expect("array len"),
                len_value,
            )
            .expect("store array len");

        let elem_size = self.value_size_align(elem_ty).0.max(1);
        let is_string = if *elem_ty == Ty::String { 1 } else { 0 };
        let data = if len == 0 {
            self.ptr_type().const_null()
        } else {
            self.call_runtime_value(
                "tess_array_buf_new",
                &[
                    len_value.into(),
                    i64_ty.const_int(elem_size, false).into(),
                    self.context.i32_type().const_int(is_string, false).into(),
                ],
            )
            .expect("allocate array data")
            .into_pointer_value()
        };
        self.builder
            .build_store(
                self.builder
                    .build_struct_gep(array_ty, object, 1, "array.data")
                    .expect("array data"),
                data,
            )
            .expect("store array data");
        object
    }

    fn array_data_pointer(&mut self, object: PointerValue<'ctx>) -> Option<PointerValue<'ctx>> {
        let array_ty = self.array_llvm_ty();
        let field = self
            .builder
            .build_struct_gep(array_ty, object, 1, "array.data")
            .ok()?;
        self.builder
            .build_load(self.ptr_type(), field, "array.data")
            .ok()
            .map(|value| value.into_pointer_value())
    }

    // ------------------------------------------------------------------
    // Impl / trait resolution
    // ------------------------------------------------------------------

    fn find_method(&self, ty: &Ty, method: &str) -> Option<MethodRef<'p>> {
        let name = self_ty_name(ty)?;
        self.impls.iter().find_map(|impl_decl| {
            let self_name = type_path_name(&impl_decl.self_ty)?;
            if self_name != name {
                return None;
            }
            let decl = impl_decl
                .methods
                .iter()
                .find(|decl| decl.name.name == method)?;
            Some(MethodRef { decl, impl_decl })
        })
    }

    fn find_assoc_method(&self, type_name: &str, method: &str) -> Option<MethodRef<'p>> {
        self.impls.iter().find_map(|impl_decl| {
            let self_name = type_path_name(&impl_decl.self_ty)?;
            if self_name != type_name {
                return None;
            }
            let decl = impl_decl.methods.iter().find(|decl| {
                decl.name.name == method
                    && !decl
                        .params
                        .first()
                        .is_some_and(|param| param.name.name == "self")
            })?;
            Some(MethodRef { decl, impl_decl })
        })
    }

    fn infer_method_subst(
        &self,
        method: &MethodRef<'p>,
        self_ty: &Ty,
        args: &[Expr],
        associated: bool,
    ) -> GResult<HashMap<String, Ty>> {
        let mut map = HashMap::new();
        map.insert("Self".to_string(), self_ty.clone());

        let mut generic_set: HashSet<String> = generics_of(method.decl.generics.as_ref())
            .into_iter()
            .collect();
        if let TypeExprKind::Path {
            args: impl_args, ..
        } = &method.impl_decl.self_ty.kind
        {
            for arg in impl_args {
                if let Some(name) = bare_type_name(arg) {
                    generic_set.insert(name);
                }
            }
        }
        if let Some(trait_ty) = &method.impl_decl.trait_ty {
            if let TypeExprKind::Path {
                args: trait_args, ..
            } = &trait_ty.kind
            {
                for arg in trait_args {
                    if let Some(name) = bare_type_name(arg) {
                        generic_set.insert(name);
                    }
                }
            }
        }

        let self_types = match self_ty {
            Ty::Struct(_, args) | Ty::Enum(_, args) => args.clone(),
            _ => Vec::new(),
        };
        if let TypeExprKind::Path {
            args: impl_args, ..
        } = &method.impl_decl.self_ty.kind
        {
            for (arg, actual) in impl_args.iter().zip(self_types.iter()) {
                if let Some(name) = bare_type_name(arg) {
                    map.insert(name, actual.clone());
                }
            }
        }

        let offset = if !associated
            && method
                .decl
                .params
                .first()
                .is_some_and(|param| param.name.name == "self")
        {
            1
        } else {
            0
        };
        for (param, arg) in method.decl.params.iter().skip(offset).zip(args.iter()) {
            if let Some(ty) = &param.ty {
                let actual = self.ty_of(arg)?;
                self.unify_decl_type(ty, &actual, &generic_set, &mut map);
            }
        }
        Ok(map)
    }

    fn unify_decl_type(
        &self,
        decl: &TypeExpr,
        actual: &Ty,
        generics: &HashSet<String>,
        map: &mut HashMap<String, Ty>,
    ) {
        match &decl.kind {
            TypeExprKind::Path { path, args } => {
                let name = path.last().map(|ident| ident.name.as_str()).unwrap_or("");
                if args.is_empty() && generics.contains(name) {
                    map.entry(name.to_string())
                        .or_insert_with(|| actual.clone());
                    return;
                }
                match (name, actual) {
                    ("Option", Ty::Option(inner)) => {
                        if let Some(arg) = args.first() {
                            self.unify_decl_type(arg, inner, generics, map);
                        }
                    }
                    ("Result", Ty::Result(ok, err)) => {
                        if let Some(arg) = args.first() {
                            self.unify_decl_type(arg, ok, generics, map);
                        }
                        if let Some(arg) = args.get(1) {
                            self.unify_decl_type(arg, err, generics, map);
                        }
                    }
                    _ => match actual {
                        Ty::Struct(_, actual_args) | Ty::Enum(_, actual_args) => {
                            for (arg, actual) in args.iter().zip(actual_args.iter()) {
                                self.unify_decl_type(arg, actual, generics, map);
                            }
                        }
                        _ => {}
                    },
                }
            }
            TypeExprKind::Array { elem, .. } => {
                if let Ty::Array(inner) | Ty::ArrayN(inner, _) = actual {
                    self.unify_decl_type(elem, inner, generics, map);
                }
            }
            TypeExprKind::Ref { ty, .. } => {
                if let Ty::Ref { inner, .. } = actual {
                    self.unify_decl_type(ty, inner, generics, map);
                }
            }
            TypeExprKind::Option(inner) => {
                if let Ty::Option(actual_inner) = actual {
                    self.unify_decl_type(inner, actual_inner, generics, map);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Value helpers
    // ------------------------------------------------------------------

    fn stored_value(&self, ty: &Ty, value: CValue<'ctx>) -> BasicValueEnum<'ctx> {
        match ty {
            Ty::Unit => self.context.i8_type().const_zero().into(),
            _ => value.basic(),
        }
    }

    fn materialize_load(&mut self, ty: &Ty, value: BasicValueEnum<'ctx>) -> GResult<CValue<'ctx>> {
        match ty {
            Ty::String => {
                let retained = self
                    .call_runtime_value("tess_str_retain", &[value])
                    .expect("retain string");
                Ok(CValue::string(retained.into_pointer_value(), true))
            }
            _ => Ok(CValue::raw(ty.clone(), value)),
        }
    }

    fn ensure_owned(&mut self, value: CValue<'ctx>) -> CValue<'ctx> {
        let mut seen = Vec::new();
        self.ensure_owned_seen(value, &mut seen)
    }

    fn ensure_owned_seen(&mut self, value: CValue<'ctx>, seen: &mut Vec<String>) -> CValue<'ctx> {
        if value.owned {
            return value;
        }
        match &value.ty {
            Ty::String => {
                let retained = self
                    .call_runtime_value("tess_str_retain", &[value.basic()])
                    .expect("retain string");
                CValue::string(retained.into_pointer_value(), true)
            }
            ty if is_composite(ty) => {
                let cloned = self.clone_composite_seen(&value, seen);
                CValue::owned_composite(value.ty.clone(), cloned)
            }
            _ => value,
        }
    }

    /// Key used to cut recursive composite types during deep copy/release.
    fn composite_key(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Struct(name, _) => Some(format!("struct:{name}")),
            Ty::Enum(name, _) => Some(format!("enum:{name}")),
            Ty::Option(_) => Some("option".to_string()),
            Ty::Result(_, _) => Some("result".to_string()),
            _ => None,
        }
    }

    /// Whether values of `ty` carry heap-managed references (possibly nested
    /// inside struct/enum fields) that must be retained and released.
    fn ty_has_nested_arc(&self, ty: &Ty) -> bool {
        let mut seen = Vec::new();
        self.ty_has_nested_arc_inner(ty, 0, &mut seen)
    }

    fn ty_has_nested_arc_inner(&self, ty: &Ty, depth: u32, seen: &mut Vec<String>) -> bool {
        if depth > 32 {
            return false;
        }
        match ty {
            Ty::String | Ty::Array(_) | Ty::ArrayN(_, _) => true,
            Ty::Struct(name, _) | Ty::Enum(name, _) => {
                let key = name.to_string();
                // A cycle through a named type contributes no new references;
                // treating it as ARC-free keeps the answer conservative (a
                // missed release leaks, while a false positive would double
                // free).
                if seen.contains(&key) {
                    return false;
                }
                seen.push(key);
                let result = if matches!(ty, Ty::Struct(_, _)) {
                    self.struct_inst(ty)
                        .map(|inst| {
                            inst.fields.iter().any(|field| {
                                self.ty_has_nested_arc_inner(&field.ty, depth + 1, seen)
                            })
                        })
                        .unwrap_or(false)
                } else {
                    self.enum_inst(ty)
                        .map(|inst| {
                            inst.variants.iter().any(|variant| {
                                variant.fields.iter().any(|field| {
                                    self.ty_has_nested_arc_inner(field, depth + 1, seen)
                                })
                            })
                        })
                        .unwrap_or(false)
                };
                seen.pop();
                result
            }
            Ty::Option(_) | Ty::Result(_, _) => {
                let key = if matches!(ty, Ty::Option(_)) {
                    "Option".to_string()
                } else {
                    "Result".to_string()
                };
                if seen.contains(&key) {
                    return false;
                }
                seen.push(key);
                let result =
                    self.enum_inst(ty)
                        .map(|inst| {
                            inst.variants.iter().any(|variant| {
                                variant.fields.iter().any(|field| {
                                    self.ty_has_nested_arc_inner(field, depth + 1, seen)
                                })
                            })
                        })
                        .unwrap_or(false);
                seen.pop();
                result
            }
            _ => false,
        }
    }

    fn shallow_copy_composite(&mut self, value: &CValue<'ctx>) -> PointerValue<'ctx> {
        let size = self.object_size(&value.ty);
        let pointer = self.alloc_object(size);
        self.builder
            .build_memcpy(
                pointer,
                8,
                value.pointer(),
                8,
                self.context.i64_type().const_int(size, false),
            )
            .expect("copy composite");
        pointer
    }

    fn clone_composite_seen(
        &mut self,
        value: &CValue<'ctx>,
        seen: &mut Vec<String>,
    ) -> PointerValue<'ctx> {
        if let Ty::Array(elem) | Ty::ArrayN(elem, _) = &value.ty {
            let elem_size = self.value_size_align(elem).0.max(1);
            let cloned = self
                .call_runtime_value(
                    "tess_array_clone",
                    &[
                        value.basic(),
                        self.context.i64_type().const_int(elem_size, false).into(),
                    ],
                )
                .expect("clone array");
            return cloned.into_pointer_value();
        }
        // Recursive composite types cannot be deep-copied forever; share the
        // nested value instead. `release_value_seen` applies the same cut, so
        // the shared pointer is neither retained nor released.
        let key = self.composite_key(&value.ty);
        if let Some(key) = &key {
            if seen.contains(key) {
                return self.shallow_copy_composite(value);
            }
            seen.push(key.clone());
        }
        let result = if let Ty::Struct(_, _) = &value.ty {
            match self.struct_inst(&value.ty) {
                Ok(inst) => {
                    let struct_ty = self.struct_llvm_ty(&value.ty, &inst);
                    let size = self.struct_inst_size(&inst);
                    let pointer = self.alloc_object(size);
                    for (index, field) in inst.fields.iter().enumerate() {
                        if field.ty == Ty::Unit {
                            continue;
                        }
                        let source = self
                            .builder
                            .build_struct_gep(
                                struct_ty,
                                value.pointer(),
                                index as u32,
                                "copy.field",
                            )
                            .expect("source field");
                        let loaded = self
                            .builder
                            .build_load(self.llvm_value_type_or_i8(&field.ty), source, "copy.load")
                            .expect("load field");
                        let owned =
                            self.ensure_owned_seen(CValue::raw(field.ty.clone(), loaded), seen);
                        let target = self
                            .builder
                            .build_struct_gep(struct_ty, pointer, index as u32, "copy.dest")
                            .expect("dest field");
                        self.builder
                            .build_store(target, self.stored_value(&field.ty, owned))
                            .expect("store copied field");
                    }
                    pointer
                }
                Err(_) => self.shallow_copy_composite(value),
            }
        } else if matches!(&value.ty, Ty::Enum(_, _) | Ty::Option(_) | Ty::Result(_, _)) {
            match self.enum_inst(&value.ty) {
                Ok(inst) => self.clone_enum_value(value.pointer(), &value.ty, &inst, seen),
                Err(_) => self.shallow_copy_composite(value),
            }
        } else {
            self.shallow_copy_composite(value)
        };
        if key.is_some() {
            seen.pop();
        }
        result
    }

    fn clone_enum_value(
        &mut self,
        source: PointerValue<'ctx>,
        ty: &Ty,
        inst: &EnumInst,
        seen: &mut Vec<String>,
    ) -> PointerValue<'ctx> {
        let enum_ty = self.enum_llvm_ty(inst);
        let size = self.enum_size(inst);
        let pointer = self.alloc_object(size);
        let i64_ty = self.context.i64_type();
        let tag_ptr = self
            .builder
            .build_struct_gep(enum_ty, source, 0, "copy.tag.src")
            .expect("source tag");
        let tag = self
            .builder
            .build_load(i64_ty, tag_ptr, "copy.tag")
            .expect("load tag")
            .into_int_value();
        let dest_tag_ptr = self
            .builder
            .build_struct_gep(enum_ty, pointer, 0, "copy.tag.dest")
            .expect("dest tag");
        self.builder
            .build_store(dest_tag_ptr, tag)
            .expect("store tag");

        let merge = self.append_block("copy.enum.end");
        if inst.variants.is_empty() {
            self.builder
                .build_unconditional_branch(merge)
                .expect("branch");
            self.builder.position_at_end(merge);
            return pointer;
        }
        for (index, variant) in inst.variants.iter().enumerate() {
            let case_block = self.append_block("copy.enum.case");
            let next_block = self.append_block("copy.enum.next");
            let is_case = self
                .builder
                .build_int_compare(
                    IntPredicate::EQ,
                    tag,
                    i64_ty.const_int(index as u64, false),
                    "copy.case",
                )
                .expect("compare tag");
            self.builder
                .build_conditional_branch(is_case, case_block, next_block)
                .expect("branch on tag");
            self.builder.position_at_end(case_block);
            if !variant.fields.is_empty() {
                let payload_ty = self.payload_struct_ty(&variant.fields);
                let source_payload = self
                    .builder
                    .build_struct_gep(enum_ty, source, 1, "copy.payload.src")
                    .expect("source payload");
                let dest_payload = self
                    .builder
                    .build_struct_gep(enum_ty, pointer, 1, "copy.payload.dest")
                    .expect("dest payload");
                for (field_index, field) in variant.fields.iter().enumerate() {
                    if *field == Ty::Unit {
                        continue;
                    }
                    let source_field = self
                        .builder
                        .build_struct_gep(
                            payload_ty,
                            source_payload,
                            field_index as u32,
                            "copy.payload.field",
                        )
                        .expect("source payload field");
                    let loaded = self
                        .builder
                        .build_load(
                            self.llvm_value_type_or_i8(field),
                            source_field,
                            "copy.payload.load",
                        )
                        .expect("load payload field");
                    let owned = self.ensure_owned_seen(CValue::raw(field.clone(), loaded), seen);
                    let dest_field = self
                        .builder
                        .build_struct_gep(
                            payload_ty,
                            dest_payload,
                            field_index as u32,
                            "copy.payload.dest",
                        )
                        .expect("dest payload field");
                    self.builder
                        .build_store(dest_field, self.stored_value(field, owned))
                        .expect("store payload field");
                }
            }
            self.builder
                .build_unconditional_branch(merge)
                .expect("branch");
            self.builder.position_at_end(next_block);
        }
        self.builder
            .build_unconditional_branch(merge)
            .expect("branch");
        self.builder.position_at_end(merge);
        let _ = ty;
        pointer
    }

    /// Release the references owned by a value of `ty` (without freeing the
    /// object shell), recursing into struct fields and enum payloads.
    fn release_value(&mut self, ty: &Ty, value: BasicValueEnum<'ctx>) {
        let mut seen = Vec::new();
        self.release_value_seen(ty, value, &mut seen);
    }

    fn release_value_seen(&mut self, ty: &Ty, value: BasicValueEnum<'ctx>, seen: &mut Vec<String>) {
        match ty {
            Ty::String => {
                self.call_runtime_void("tess_str_release", &[value]);
            }
            Ty::Array(_) | Ty::ArrayN(_, _) => {
                self.call_runtime_void("tess_array_release", &[value]);
            }
            Ty::Struct(_, _) => {
                let Some(key) = self.composite_key(ty) else {
                    return;
                };
                if seen.contains(&key) {
                    return;
                }
                seen.push(key);
                if let Ok(inst) = self.struct_inst(ty) {
                    let struct_ty = self.struct_llvm_ty(ty, &inst);
                    let object = value.into_pointer_value();
                    for (index, field) in inst.fields.iter().enumerate() {
                        if !self.ty_has_nested_arc(&field.ty) {
                            continue;
                        }
                        let field_ptr = self
                            .builder
                            .build_struct_gep(struct_ty, object, index as u32, "drop.field")
                            .expect("release field");
                        let loaded = self
                            .builder
                            .build_load(
                                self.llvm_value_type_or_i8(&field.ty),
                                field_ptr,
                                "drop.load",
                            )
                            .expect("load field to release");
                        self.release_value_seen(&field.ty, loaded, seen);
                    }
                }
                seen.pop();
            }
            Ty::Enum(_, _) | Ty::Option(_) | Ty::Result(_, _) => {
                let Some(key) = self.composite_key(ty) else {
                    return;
                };
                if seen.contains(&key) {
                    return;
                }
                seen.push(key);
                if let Ok(inst) = self.enum_inst(ty) {
                    self.release_enum_value(value.into_pointer_value(), &inst, seen);
                }
                seen.pop();
            }
            _ => {}
        }
    }

    fn release_enum_value(
        &mut self,
        object: PointerValue<'ctx>,
        inst: &EnumInst,
        seen: &mut Vec<String>,
    ) {
        let enum_ty = self.enum_llvm_ty(inst);
        let i64_ty = self.context.i64_type();
        let tag_ptr = self
            .builder
            .build_struct_gep(enum_ty, object, 0, "drop.tag.ptr")
            .expect("enum tag");
        let tag = self
            .builder
            .build_load(i64_ty, tag_ptr, "drop.tag")
            .expect("load tag")
            .into_int_value();
        let merge = self.append_block("drop.enum.end");
        for (index, variant) in inst.variants.iter().enumerate() {
            if variant.fields.is_empty() {
                continue;
            }
            let case_block = self.append_block("drop.enum.case");
            let next_block = self.append_block("drop.enum.next");
            let is_case = self
                .builder
                .build_int_compare(
                    IntPredicate::EQ,
                    tag,
                    i64_ty.const_int(index as u64, false),
                    "drop.case",
                )
                .expect("compare tag");
            self.builder
                .build_conditional_branch(is_case, case_block, next_block)
                .expect("branch on tag");
            self.builder.position_at_end(case_block);
            let payload_ty = self.payload_struct_ty(&variant.fields);
            let payload = self
                .builder
                .build_struct_gep(enum_ty, object, 1, "drop.payload")
                .expect("payload");
            for (field_index, field) in variant.fields.iter().enumerate() {
                if !self.ty_has_nested_arc(field) {
                    continue;
                }
                let field_ptr = self
                    .builder
                    .build_struct_gep(payload_ty, payload, field_index as u32, "drop.field")
                    .expect("payload field");
                let loaded = self
                    .builder
                    .build_load(self.llvm_value_type_or_i8(field), field_ptr, "drop.load")
                    .expect("load payload field");
                self.release_value_seen(field, loaded, seen);
            }
            self.builder
                .build_unconditional_branch(merge)
                .expect("branch");
            self.builder.position_at_end(next_block);
        }
        self.builder
            .build_unconditional_branch(merge)
            .expect("branch");
        self.builder.position_at_end(merge);
    }

    /// Release an argument value after a call. Composite arguments are
    /// transferred to the callee (which releases them on exit), so only the
    /// caller-side string reference is dropped here, matching the callee's
    /// parameter retain.
    fn release_call_arg(&mut self, value: CValue<'ctx>) {
        if value.ty == Ty::String && value.owned {
            self.call_runtime_void("tess_str_release", &[value.basic()]);
        }
    }

    fn release_temp(&mut self, value: CValue<'ctx>) {
        if !value.owned {
            return;
        }
        match &value.ty {
            Ty::String => self.call_runtime_void("tess_str_release", &[value.basic()]),
            Ty::Array(_) | Ty::ArrayN(_, _) => {
                self.call_runtime_void("tess_array_release_temp", &[value.basic()])
            }
            ty if is_composite(ty) => {
                let basic = value.basic();
                self.release_value(ty, basic);
            }
            _ => {}
        }
    }

    fn deref_value(&mut self, value: CValue<'ctx>) -> GResult<CValue<'ctx>> {
        let Ty::Ref { inner, .. } = value.ty.clone() else {
            return Ok(value);
        };
        if is_composite(&inner) {
            return Ok(CValue::composite(*inner, value.pointer()));
        }
        let loaded = self
            .builder
            .build_load(self.llvm_value_type_or_i8(&inner), value.pointer(), "deref")
            .expect("deref reference");
        self.materialize_load(&inner, loaded)
    }

    fn coerce(&mut self, value: CValue<'ctx>, to: &Ty, span: Span) -> GResult<CValue<'ctx>> {
        if value.ty == *to {
            return Ok(value);
        }
        match (&value.ty, to) {
            (Ty::Int(from), Ty::Int(target)) => {
                let value_ty = value.int_value();
                let target_ty = self.int_type(*target);
                let from_bits = self.int_type(*from).get_bit_width();
                let to_bits = target_ty.get_bit_width();
                let casted = if to_bits < from_bits {
                    self.builder
                        .build_int_truncate(value_ty, target_ty, "coerce")
                } else if from.is_signed() {
                    self.builder
                        .build_int_s_extend(value_ty, target_ty, "coerce")
                } else {
                    self.builder
                        .build_int_z_extend(value_ty, target_ty, "coerce")
                }
                .expect("coerce integer");
                Ok(CValue::int(*target, casted))
            }
            _ => error_at(
                "E4001",
                format!("expected `{to}`, found `{}`", value.ty),
                span,
            ),
        }
    }

    fn emit_release_scope(&mut self, index: usize) {
        let Some(scope) = self.scopes.get(index) else {
            return;
        };
        let slots: Vec<VarSlot<'ctx>> = scope
            .vars
            .values()
            .filter(|slot| self.ty_has_nested_arc(&slot.ty))
            .cloned()
            .collect();
        for slot in slots {
            let loaded = self
                .builder
                .build_load(self.llvm_value_type_or_i8(&slot.ty), slot.ptr, "drop")
                .expect("load value to release");
            self.release_value(&slot.ty, loaded);
        }
    }

    fn emit_release_all_scopes(&mut self) {
        for index in (0..self.scopes.len()).rev() {
            self.emit_release_scope(index);
        }
    }

    fn emit_release_scopes_above(&mut self, depth: usize) {
        for index in (depth..self.scopes.len()).rev() {
            self.emit_release_scope(index);
        }
    }

    fn emit_default_return(&mut self, ret: &Ty) {
        self.emit_frame_pop();
        match ret {
            Ty::Unit => {
                self.builder.build_return(None).expect("default return");
            }
            Ty::Bool => {
                let value = self.context.bool_type().const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default bool return");
            }
            Ty::Char => {
                let value = self.context.i32_type().const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default char return");
            }
            Ty::Int(ty) => {
                let value = self.int_type(*ty).const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default int return");
            }
            Ty::Float(FloatTy::F32) => {
                let value = self.context.f32_type().const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default f32 return");
            }
            Ty::Float(FloatTy::F64) => {
                let value = self.context.f64_type().const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default f64 return");
            }
            _ => {
                let value = self.ptr_type().const_null();
                self.builder
                    .build_return(Some(&value))
                    .expect("default pointer return");
            }
        }
    }

    fn emit_string_literal(&mut self, text: &str) -> CValue<'ctx> {
        let global = self
            .builder
            .build_global_string_ptr(text, "tess.str")
            .expect("string literal global");
        let pointer = global.as_pointer_value();
        let length = self.context.i64_type().const_int(text.len() as u64, false);
        let value = self
            .call_runtime_value("tess_str_new", &[pointer.into(), length.into()])
            .expect("create string literal");
        CValue::string(value.into_pointer_value(), true)
    }

    fn i32_to_bool(&mut self, value: BasicValueEnum<'ctx>) -> IntValue<'ctx> {
        let zero = self.context.i32_type().const_zero();
        self.builder
            .build_int_compare(IntPredicate::NE, value.into_int_value(), zero, "to_bool")
            .expect("convert i32 to bool")
    }

    fn call_runtime_value(
        &mut self,
        name: &str,
        args: &[BasicValueEnum<'ctx>],
    ) -> Option<BasicValueEnum<'ctx>> {
        let function = self.runtime_fn(name);
        let args: Vec<BasicMetadataValueEnum<'ctx>> =
            args.iter().map(|value| (*value).into()).collect();
        let call = self
            .builder
            .build_call(function, &args, "rt")
            .expect("runtime call");
        match call.try_as_basic_value() {
            ValueKind::Basic(value) => Some(value),
            ValueKind::Instruction(_) => None,
        }
    }

    fn call_runtime_void(&mut self, name: &str, args: &[BasicValueEnum<'ctx>]) {
        let function = self.runtime_fn(name);
        let args: Vec<BasicMetadataValueEnum<'ctx>> =
            args.iter().map(|value| (*value).into()).collect();
        self.builder
            .build_call(function, &args, "")
            .expect("runtime call");
    }

    // ------------------------------------------------------------------
    // Low-level helpers
    // ------------------------------------------------------------------

    fn ptr_type(&self) -> inkwell::types::PointerType<'ctx> {
        self.context.ptr_type(AddressSpace::default())
    }

    fn const_int_value(&self, ty: IntType<'ctx>, value: i128) -> IntValue<'ctx> {
        let bits = ty.get_bit_width();
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let pattern = (value as i64 as u64) & mask;
        ty.const_int(pattern, true)
    }

    fn int_type(&self, ty: IntTy) -> IntType<'ctx> {
        match ty {
            IntTy::I8 | IntTy::U8 => self.context.i8_type(),
            IntTy::I16 | IntTy::U16 => self.context.i16_type(),
            IntTy::I32 | IntTy::U32 => self.context.i32_type(),
            IntTy::I64 | IntTy::U64 => self.context.i64_type(),
        }
    }

    fn entry_alloca(&mut self, ty: &Ty, name: &str) -> PointerValue<'ctx> {
        let basic = self.llvm_value_type_or_i8(ty);
        let entry = self.current_entry.expect("entry block");
        if let Some(first) = entry.get_first_instruction() {
            self.alloca_builder.position_before(&first);
        } else {
            self.alloca_builder.position_at_end(entry);
        }
        self.alloca_builder
            .build_alloca(basic, name)
            .expect("alloca local")
    }

    fn append_block(&self, name: &str) -> inkwell::basic_block::BasicBlock<'ctx> {
        self.context
            .append_basic_block(self.current_fn.expect("current function"), name)
    }

    fn ensure_open_block(&mut self, name: &str) {
        let terminated = self
            .builder
            .get_insert_block()
            .and_then(|block| block.get_terminator())
            .is_some();
        if terminated {
            let block = self.append_block(name);
            self.builder.position_at_end(block);
        }
    }

    fn is_terminated(&self) -> bool {
        self.builder
            .get_insert_block()
            .and_then(|block| block.get_terminator())
            .is_some()
    }

    fn lookup_var(&self, name: &str) -> Option<VarSlot<'ctx>> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.vars.get(name).cloned())
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum CheckedOp {
    Add,
    Sub,
    Mul,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FormatPart {
    Text(String),
    Hole,
}

fn generics_of(generics: Option<&crate::ast::Generics>) -> Vec<String> {
    generics
        .map(|generics| {
            generics
                .params
                .iter()
                .map(|param| param.name.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn method_generics(method: &MethodRef<'_>, _self_ty: &Ty) -> Vec<String> {
    let mut names = Vec::new();
    if let TypeExprKind::Path { args, .. } = &method.impl_decl.self_ty.kind {
        for arg in args {
            if let Some(name) = bare_type_name(arg) {
                names.push(name);
            }
        }
    }
    if let Some(trait_ty) = &method.impl_decl.trait_ty {
        if let TypeExprKind::Path { args, .. } = &trait_ty.kind {
            for arg in args {
                if let Some(name) = bare_type_name(arg) {
                    names.push(name);
                }
            }
        }
    }
    for generic in generics_of(method.decl.generics.as_ref()) {
        names.push(generic);
    }
    names
}

fn bare_type_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, args } if args.is_empty() => {
            let name = path.last()?.name.clone();
            if is_builtin_type(&name) {
                None
            } else {
                Some(name)
            }
        }
        _ => None,
    }
}

fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "Unit"
            | "Bool"
            | "Char"
            | "String"
            | "Int"
            | "Int8"
            | "Int16"
            | "Int32"
            | "Int64"
            | "UInt8"
            | "UInt16"
            | "UInt32"
            | "UInt64"
            | "Float32"
            | "Float64"
            | "Option"
            | "Result"
            | "Self"
    )
}

fn self_ty_name(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Struct(name, _) | Ty::Enum(name, _) => Some(name),
        Ty::Ref { inner, .. } => self_ty_name(inner),
        _ => None,
    }
}

/// Turn a canonical type name into an LLVM-symbol-safe fragment.
fn sanitize_symbol(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    out.trim_matches('_').to_string()
}

fn type_path_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, .. } => path.last().map(|ident| ident.name.clone()),
        _ => None,
    }
}

fn parse_format_template(template: &str) -> Vec<FormatPart> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut chars = template.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '{' => match chars.peek() {
                Some('{') => {
                    chars.next();
                    text.push('{');
                }
                Some('}') => {
                    chars.next();
                    if !text.is_empty() {
                        parts.push(FormatPart::Text(std::mem::take(&mut text)));
                    }
                    parts.push(FormatPart::Hole);
                }
                _ => text.push('{'),
            },
            '}' => match chars.peek() {
                Some('}') => {
                    chars.next();
                    text.push('}');
                }
                _ => text.push('}'),
            },
            other => text.push(other),
        }
    }

    if !text.is_empty() {
        parts.push(FormatPart::Text(text));
    }
    parts
}

fn parse_float_literal(raw: &str) -> Option<(f64, Option<FloatTy>)> {
    let text = raw.trim();
    let (body, suffix) = if let Some(stripped) = text.strip_suffix("f32") {
        (stripped, Some(FloatTy::F32))
    } else if let Some(stripped) = text.strip_suffix("f64") {
        (stripped, Some(FloatTy::F64))
    } else {
        (text, None)
    };
    let cleaned: String = body.chars().filter(|ch| *ch != '_').collect();
    let parsed: f64 = cleaned.parse().ok()?;
    let value = match suffix {
        Some(FloatTy::F32) => parsed as f32 as f64,
        _ => parsed,
    };
    Some((value, suffix))
}

fn parse_int_literal(raw: &str) -> Option<(i128, Option<IntTy>)> {
    const SUFFIXES: [(&str, IntTy); 8] = [
        ("u64", IntTy::U64),
        ("u32", IntTy::U32),
        ("u16", IntTy::U16),
        ("u8", IntTy::U8),
        ("i64", IntTy::I64),
        ("i32", IntTy::I32),
        ("i16", IntTy::I16),
        ("i8", IntTy::I8),
    ];

    let mut text = raw.trim();
    let mut suffix = None;
    for (candidate, ty) in SUFFIXES {
        if let Some(stripped) = text.strip_suffix(candidate) {
            if !stripped.is_empty() {
                suffix = Some(ty);
                text = stripped;
                break;
            }
        }
    }

    let cleaned: String = text.chars().filter(|ch| *ch != '_').collect();
    let (radix, digits) = if let Some(rest) = cleaned.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = cleaned.strip_prefix("0X") {
        (16, rest)
    } else if let Some(rest) = cleaned.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = cleaned.strip_prefix("0B") {
        (2, rest)
    } else if let Some(rest) = cleaned.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = cleaned.strip_prefix("0O") {
        (8, rest)
    } else {
        (10, cleaned.as_str())
    };

    let value = u128::from_str_radix(digits, radix).ok()?;
    Some((value as i128, suffix))
}

fn int_bits(ty: IntTy) -> u32 {
    match ty {
        IntTy::I8 | IntTy::U8 => 8,
        IntTy::I16 | IntTy::U16 => 16,
        IntTy::I32 | IntTy::U32 => 32,
        IntTy::I64 | IntTy::U64 => 64,
    }
}

fn align_up(offset: u64, align: u64) -> u64 {
    if align <= 1 {
        offset
    } else {
        offset.div_ceil(align) * align
    }
}

fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Let(item) => item.span,
        Stmt::Expr(item) => item.span,
        Stmt::Assign(item) => item.span,
        Stmt::If(item) => item.span,
        Stmt::While(item) => item.span,
        Stmt::For(item) => item.span,
        Stmt::Match(item) => item.span,
        Stmt::Return(item) => item.span,
        Stmt::Break(span) => *span,
        Stmt::Continue(span) => *span,
        Stmt::Block(block) => block.span,
    }
}

fn int_bounds(ty: IntTy) -> (i128, i128) {
    let bits = match ty {
        IntTy::I8 | IntTy::U8 => 8,
        IntTy::I16 | IntTy::U16 => 16,
        IntTy::I32 | IntTy::U32 => 32,
        IntTy::I64 | IntTy::U64 => 64,
    };
    if ty.is_signed() {
        let edge = 1i128 << (bits - 1);
        (-edge, edge - 1)
    } else {
        (0, (1i128 << bits) - 1)
    }
}
