//! M2 native code generation.
//!
//! The generator lowers the M2 subset of the AST directly to LLVM IR (no MIR
//! yet) and links it with a small C runtime (`runtime.c`) that implements
//! ARC-managed strings and console I/O.
//!
//! Supported subset: `Int*`/`Bool`/`String`, functions, `let`/assignment,
//! `if`/`else if`/`else`, `while`, `break`/`continue`, `return`, arithmetic,
//! comparisons, short-circuit logic, casts between integers, `print`/`eprint`/
//! `eprintln`/`format`/`panic`/`assert`, and the minimal String methods.
//! Everything else (structs, enums, `match`, arrays, generics, `Option`/
//! `Result`/`?`, borrows) is rejected with E4008 and deferred to M3.

// Diagnostics are intentionally rich (notes, fixes, spans); boxing every error
// value would complicate the lowering code for little practical benefit.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, IntType, StructType};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, IntValue, PointerValue,
    ValueKind,
};
use inkwell::{AddressSpace, IntPredicate};

use crate::ast;
use crate::ast::{
    AssignOp, BinaryOp, Block, Decl, Expr, ExprKind, FnDecl, Program, Stmt, TypeExpr, TypeExprKind,
    UnaryOp,
};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::ty::IntTy;

/// A value produced by code generation.
#[derive(Debug, Clone, Copy)]
struct CValue<'ctx> {
    ty: CgTy,
    val: Option<BasicValueEnum<'ctx>>,
    /// True when the value owns one String reference that must be released.
    owned: bool,
}

impl<'ctx> CValue<'ctx> {
    fn unit() -> Self {
        Self {
            ty: CgTy::Unit,
            val: None,
            owned: false,
        }
    }

    fn int(ty: IntTy, value: IntValue<'ctx>) -> Self {
        Self {
            ty: CgTy::Int(ty),
            val: Some(value.into()),
            owned: false,
        }
    }

    fn boolean(value: IntValue<'ctx>) -> Self {
        Self {
            ty: CgTy::Bool,
            val: Some(value.into()),
            owned: false,
        }
    }

    fn string(value: PointerValue<'ctx>, owned: bool) -> Self {
        Self {
            ty: CgTy::Str,
            val: Some(value.into()),
            owned,
        }
    }

    fn basic(self) -> BasicValueEnum<'ctx> {
        self.val.expect("value is present")
    }

    fn int_value(self) -> IntValue<'ctx> {
        self.basic().into_int_value()
    }
}

/// Restricted M2 value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CgTy {
    Unit,
    Bool,
    Int(IntTy),
    Str,
}

impl fmt::Display for CgTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CgTy::Unit => f.write_str("Unit"),
            CgTy::Bool => f.write_str("Bool"),
            CgTy::Int(int) => f.write_str(int.name()),
            CgTy::Str => f.write_str("String"),
        }
    }
}

#[derive(Debug, Clone)]
struct FnSig {
    name: String,
    params: Vec<CgTy>,
    ret: CgTy,
}

#[derive(Debug, Clone, Copy)]
struct VarSlot<'ctx> {
    ty: CgTy,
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

/// Generate LLVM IR text for a parsed program.
pub fn generate_llvm(program: &Program, module_name: &str) -> Result<String, Vec<Diagnostic>> {
    let context = Context::create();
    let module = context.create_module(module_name);
    let builder = context.create_builder();
    let alloca_builder = context.create_builder();

    let mut generator = Generator {
        context: &context,
        module,
        builder,
        alloca_builder,
        sigs: HashMap::new(),
        functions: HashMap::new(),
        runtime: HashMap::new(),
        scopes: Vec::new(),
        loops: Vec::new(),
        current_fn: None,
        current_entry: None,
        fn_ret: CgTy::Unit,
    };

    if let Err(diagnostic) = generator.run(program) {
        return Err(vec![diagnostic]);
    }

    if let Err(message) = generator.module.verify() {
        return Err(vec![Diagnostic::error(
            "E4008",
            format!("internal error: generated invalid LLVM module: {message}"),
            module_span(program),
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
    let module_name = source_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("tess_program");
    let ir = generate_llvm(program, module_name).map_err(BuildError::Diagnostics)?;

    if emit_llvm {
        let ll_path = output.with_extension("ll");
        fs::write(&ll_path, &ir).map_err(|err| {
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
    fs::write(&ll_path, &ir)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", ll_path.display())))?;
    fs::write(&runtime_path, include_str!("runtime.c")).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", runtime_path.display()))
    })?;

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };

    let attempt = run_clang(&clang, &output_abs, &ll_path, &runtime_path, false);
    let attempt = match attempt {
        Ok(()) => Ok(()),
        Err(first) => run_clang(&clang, &output_abs, &ll_path, &runtime_path, true)
            .map_err(|second| BuildError::Message(format!("{first}\n{second}"))),
    };

    if attempt.is_ok() {
        let _ = fs::remove_dir_all(&temp_dir);
    }

    attempt.map(|_| output_abs)
}

fn run_clang(
    clang: &Path,
    output: &Path,
    ll_path: &Path,
    runtime_path: &Path,
    use_lld: bool,
) -> Result<(), String> {
    let mut command = Command::new(clang);
    command.arg("-O2").arg("-Wno-override-module");
    if use_lld {
        command.arg("-fuse-ld=lld");
    }
    let result = command
        .arg("-o")
        .arg(output)
        .arg(ll_path)
        .arg(runtime_path)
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

fn module_span(program: &Program) -> Span {
    program.span
}

fn unsupported<T>(what: &str, span: Span) -> GResult<T> {
    Err(Diagnostic::error(
        "E4008",
        format!("M2 code generation does not support {what} yet"),
        span,
    ))
}

fn error_at<T>(code: &'static str, message: impl Into<String>, span: Span) -> GResult<T> {
    Err(Diagnostic::error(code, message, span))
}

struct Generator<'ctx> {
    context: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    alloca_builder: Builder<'ctx>,
    sigs: HashMap<String, FnSig>,
    functions: HashMap<String, FunctionValue<'ctx>>,
    runtime: HashMap<String, FunctionValue<'ctx>>,
    scopes: Vec<Scope<'ctx>>,
    loops: Vec<LoopInfo<'ctx>>,
    current_fn: Option<FunctionValue<'ctx>>,
    current_entry: Option<inkwell::basic_block::BasicBlock<'ctx>>,
    fn_ret: CgTy,
}

impl<'ctx> Generator<'ctx> {
    fn run(&mut self, program: &Program) -> GResult<()> {
        self.collect_declarations(program)?;
        self.declare_runtime();
        self.declare_functions();
        self.define_functions(program)?;
        self.emit_main_wrapper(program)
    }

    // ------------------------------------------------------------------
    // Declarations
    // ------------------------------------------------------------------

    fn collect_declarations(&mut self, program: &Program) -> GResult<()> {
        for decl in &program.decls {
            match decl {
                Decl::Fn(function) => {
                    let sig = self.collect_fn_sig(function)?;
                    self.sigs.insert(sig.name.clone(), sig);
                }
                Decl::Import(_) => {
                    // Imports are resolved by M1; the M2 runtime has no module
                    // bindings yet, so they are ignored here.
                }
                Decl::Const(constant) => {
                    return unsupported("constant declarations", constant.span);
                }
                Decl::TypeAlias(alias) => {
                    return unsupported("type aliases", alias.span);
                }
                Decl::Struct(item) => return unsupported("struct declarations", item.span),
                Decl::Enum(item) => return unsupported("enum declarations", item.span),
                Decl::Trait(item) => return unsupported("trait declarations", item.span),
                Decl::Impl(item) => return unsupported("impl blocks", item.span),
                Decl::Test(item) => return unsupported("test blocks", item.span),
            }
        }
        Ok(())
    }

    fn collect_fn_sig(&mut self, function: &FnDecl) -> GResult<FnSig> {
        if function.generics.is_some() || function.where_clause.is_some() {
            return unsupported("generic functions", function.span);
        }

        let mut params = Vec::with_capacity(function.params.len());
        for param in &function.params {
            let Some(ty) = &param.ty else {
                return unsupported("`self` receivers", param.span);
            };
            params.push(self.resolve_type(ty)?);
        }

        let ret = self.resolve_type(&function.ret)?;
        Ok(FnSig {
            name: mangle(&function.name.name),
            params,
            ret,
        })
    }

    fn resolve_type(&mut self, ty: &TypeExpr) -> GResult<CgTy> {
        match &ty.kind {
            TypeExprKind::Unit => Ok(CgTy::Unit),
            TypeExprKind::Path { path, args } if args.is_empty() => {
                let Some(last) = path.last() else {
                    return unsupported("empty type paths", ty.span);
                };
                let resolved = match last.name.as_str() {
                    "Unit" => CgTy::Unit,
                    "Bool" => CgTy::Bool,
                    "String" => CgTy::Str,
                    "Int" => CgTy::Int(IntTy::I64),
                    name => match IntTy::from_name(name) {
                        Some(int) => CgTy::Int(int),
                        None => return unsupported(&format!("type `{name}`"), ty.span),
                    },
                };
                Ok(resolved)
            }
            _ => unsupported("this type", ty.span),
        }
    }

    fn declare_runtime(&mut self) {
        let ptr_ty = self.ptr_type().as_basic_type_enum();
        let i64_basic = self.context.i64_type().as_basic_type_enum();
        let i32_basic = self.context.i32_type().as_basic_type_enum();

        self.declare_runtime_fn("tess_str_new", Some(ptr_ty), &[ptr_ty, i64_basic]);
        self.declare_runtime_fn("tess_str_retain", Some(ptr_ty), &[ptr_ty]);
        self.declare_runtime_fn("tess_str_release", None, &[ptr_ty]);
        self.declare_runtime_fn("tess_str_concat", Some(ptr_ty), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_eq", Some(i32_basic), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_cmp", Some(i32_basic), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_len", Some(i64_basic), &[ptr_ty]);
        self.declare_runtime_fn("tess_str_contains", Some(i32_basic), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_starts_with", Some(i32_basic), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_ends_with", Some(i32_basic), &[ptr_ty, ptr_ty]);
        self.declare_runtime_fn("tess_str_trim", Some(ptr_ty), &[ptr_ty]);
        self.declare_runtime_fn("tess_str_to_upper", Some(ptr_ty), &[ptr_ty]);
        self.declare_runtime_fn("tess_str_to_lower", Some(ptr_ty), &[ptr_ty]);
        self.declare_runtime_fn("tess_i64_to_str", Some(ptr_ty), &[i64_basic]);
        self.declare_runtime_fn("tess_bool_to_str", Some(ptr_ty), &[i32_basic]);
        self.declare_runtime_fn("tess_print", None, &[ptr_ty]);
        self.declare_runtime_fn("tess_eprint", None, &[ptr_ty]);
        self.declare_runtime_fn("tess_eprintln", None, &[ptr_ty]);
        self.declare_runtime_fn("tess_panic", None, &[ptr_ty]);
        self.declare_runtime_fn("tess_panic_overflow", None, &[]);
        self.declare_runtime_fn("tess_panic_div_zero", None, &[]);
        self.declare_runtime_fn("tess_exit", None, &[i32_basic]);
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

    fn declare_functions(&mut self) {
        for sig in self.sigs.values() {
            let params: Vec<BasicMetadataTypeEnum<'ctx>> = sig
                .params
                .iter()
                .map(|ty| {
                    self.llvm_basic(*ty)
                        .expect("supported parameter type")
                        .into()
                })
                .collect();
            let fn_ty = match sig.ret {
                CgTy::Unit => self.context.void_type().fn_type(&params, false),
                ret => self
                    .llvm_basic(ret)
                    .expect("supported return type")
                    .fn_type(&params, false),
            };
            let function = self.module.add_function(&sig.name, fn_ty, None);
            self.functions.insert(sig.name.clone(), function);
        }
    }

    fn define_functions(&mut self, program: &Program) -> GResult<()> {
        for decl in &program.decls {
            if let Decl::Fn(function) = decl {
                self.define_function(function)?;
            }
        }
        Ok(())
    }

    fn define_function(&mut self, function: &FnDecl) -> GResult<()> {
        let mangled = mangle(&function.name.name);
        let fn_value = *self
            .functions
            .get(&mangled)
            .expect("function declared before definition");
        let sig = self
            .sigs
            .get(&mangled)
            .expect("signature collected")
            .clone();

        let entry = self.context.append_basic_block(fn_value, "entry");
        self.builder.position_at_end(entry);
        self.current_fn = Some(fn_value);
        self.current_entry = Some(entry);
        self.fn_ret = sig.ret;
        self.scopes.clear();
        self.loops.clear();
        self.scopes.push(Scope::default());

        for (index, (param, ty)) in function.params.iter().zip(sig.params.iter()).enumerate() {
            let raw = fn_value
                .get_nth_param(index as u32)
                .expect("parameter value");
            let value = if *ty == CgTy::Str {
                self.call_runtime_value("tess_str_retain", &[raw])
                    .expect("retain returns a value")
            } else {
                raw
            };
            let alloca = self.entry_alloca(*ty, &format!("param.{}", param.name.name));
            self.builder
                .build_store(alloca, value)
                .expect("store parameter");
            self.scopes[0].vars.insert(
                param.name.name.clone(),
                VarSlot {
                    ty: *ty,
                    ptr: alloca,
                    mutable: false,
                },
            );
        }

        self.compile_block(&function.body)?;

        if !self.is_terminated() {
            self.emit_release_scope(0);
            self.emit_default_return(sig.ret);
        }

        Ok(())
    }

    fn emit_main_wrapper(&mut self, program: &Program) -> GResult<()> {
        let Some(user_main) = self.functions.get(&mangle("main")).copied() else {
            return error_at("E3001", "missing `main` function", module_span(program));
        };
        let Some(main_sig) = self.sigs.get(&mangle("main")).cloned() else {
            return error_at("E3001", "missing `main` function", module_span(program));
        };
        if main_sig.ret != CgTy::Unit || !main_sig.params.is_empty() {
            return unsupported(
                "`main` signatures other than `fn main() -> Unit`",
                module_span(program),
            );
        }

        let i32_ty = self.context.i32_type();
        let ptr_ty = self.ptr_type();
        let fn_ty = i32_ty.fn_type(&[i32_ty.into(), ptr_ty.into()], false);
        let wrapper = self.module.add_function("main", fn_ty, None);
        let entry = self.context.append_basic_block(wrapper, "entry");
        self.builder.position_at_end(entry);
        self.builder
            .build_call(user_main, &[], "")
            .expect("call user main");
        let zero = i32_ty.const_int(0, false);
        self.builder
            .build_return(Some(&zero))
            .expect("return from main");
        Ok(())
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn compile_block(&mut self, block: &Block) -> GResult<CValue<'ctx>> {
        self.scopes.push(Scope::default());
        for stmt in &block.stmts {
            self.ensure_open_block("stmt");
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
                let value = self.compile_expr(&item.value, declared)?;
                let ty = match declared {
                    Some(ty) => ty,
                    None => value.ty,
                };
                if ty == CgTy::Unit {
                    return unsupported("binding a Unit value", item.span);
                }
                let value = self.coerce(value, ty, item.value.span)?;
                let value = self.ensure_owned(value, ty);
                let alloca = self.entry_alloca(ty, &format!("local.{}", item.name.name));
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
            Stmt::For(item) => unsupported("`for` loops", item.span),
            Stmt::Match(item) => unsupported("`match` statements", item.span),
            Stmt::Return(item) => self.compile_return(item.value.as_ref(), item.span),
            Stmt::Break(span) => self.compile_jump(true, *span),
            Stmt::Continue(span) => self.compile_jump(false, *span),
            Stmt::Block(block) => {
                self.compile_block(block)?;
                Ok(())
            }
        }
    }

    fn compile_assign(&mut self, item: &ast::AssignStmt) -> GResult<()> {
        let ExprKind::Path(path) = &item.target.kind else {
            return unsupported("assignment to non-local targets", item.target.span);
        };
        if path.segments.len() != 1 {
            return unsupported("assignment through paths", item.target.span);
        }
        let name = path.segments[0].name.clone();
        let Some(slot) = self.lookup_var(&name) else {
            return error_at(
                "E3001",
                format!("undefined name `{name}`"),
                item.target.span,
            );
        };
        if !slot.mutable {
            return error_at(
                "E5002",
                format!("cannot assign to immutable binding `{name}`"),
                item.target.span,
            );
        }

        let value = self.compile_expr(&item.value, Some(slot.ty))?;
        let value = self.coerce(value, slot.ty, item.value.span)?;

        match item.op {
            AssignOp::Assign => {
                let value = self.ensure_owned(value, slot.ty);
                if slot.ty == CgTy::Str {
                    let old = self
                        .builder
                        .build_load(self.ptr_type(), slot.ptr, "old")
                        .expect("load old string");
                    self.call_runtime_void("tess_str_release", &[old]);
                }
                self.builder
                    .build_store(slot.ptr, value.basic())
                    .expect("store assignment");
                Ok(())
            }
            op => {
                let old = self
                    .builder
                    .build_load(
                        self.llvm_basic(slot.ty).expect("basic type"),
                        slot.ptr,
                        "old",
                    )
                    .expect("load assignment target");
                let old = CValue {
                    ty: slot.ty,
                    val: Some(old),
                    owned: false,
                };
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
                    .build_store(slot.ptr, result.basic())
                    .expect("store compound assignment");
                Ok(())
            }
        }
    }

    fn compile_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        else_branch: Option<&ast::ElseBranch>,
        span: Span,
    ) -> GResult<()> {
        let condition = self.compile_expr(cond, Some(CgTy::Bool))?;
        if condition.ty != CgTy::Bool {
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
                ast::ElseBranch::ElseIf(nested) => {
                    let stmt = Stmt::If((**nested).clone());
                    self.compile_stmt(&stmt)?;
                }
                ast::ElseBranch::Else(block) => {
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
        let condition = self.compile_expr(cond, Some(CgTy::Bool))?;
        if condition.ty != CgTy::Bool {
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

    fn compile_return(&mut self, value: Option<&Expr>, span: Span) -> GResult<()> {
        let result = match value {
            Some(expr) if self.fn_ret != CgTy::Unit => {
                let value = self.compile_expr(expr, Some(self.fn_ret))?;
                let value = self.coerce(value, self.fn_ret, expr.span)?;
                Some(value.basic())
            }
            Some(_) => None,
            None => None,
        };

        self.emit_release_all_scopes();
        match result {
            Some(value) => self
                .builder
                .build_return(Some(&value))
                .expect("return value"),
            None => self.builder.build_return(None).expect("return"),
        };
        let _ = span;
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

    fn compile_expr<'a>(&'a mut self, expr: &Expr, hint: Option<CgTy>) -> GResult<CValue<'ctx>>
    where
        'ctx: 'a,
    {
        match &expr.kind {
            ExprKind::Int(raw) => self.compile_int_literal(raw, hint, expr.span),
            ExprKind::Float(_) => unsupported("floating-point literals", expr.span),
            ExprKind::Str(text) => Ok(self.emit_string_literal(text)),
            ExprKind::Char(_) => unsupported("character literals", expr.span),
            ExprKind::Bool(value) => {
                let raw = if *value { 1 } else { 0 };
                let value = self.context.bool_type().const_int(raw, false);
                Ok(CValue::boolean(value))
            }
            ExprKind::Unit => Ok(CValue::unit()),
            ExprKind::None => unsupported("`none`", expr.span),
            ExprKind::SelfExpr => unsupported("`self`", expr.span),
            ExprKind::Path(path) => self.compile_path(path, expr.span),
            ExprKind::Call { callee, args } => self.compile_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.compile_method_call(receiver, &method.name, args, expr.span),
            ExprKind::Field { .. } => unsupported("field access", expr.span),
            ExprKind::Index { .. } => unsupported("indexing", expr.span),
            ExprKind::Unary { op, operand } => self.compile_unary(*op, operand, expr.span, hint),
            ExprKind::Binary { left, op, right } => {
                self.compile_binary(left, *op, right, expr.span)
            }
            ExprKind::Cast {
                expr: inner,
                ty,
                unchecked,
            } => self.compile_cast(inner, ty, *unchecked, expr.span),
            ExprKind::Try(_) => unsupported("the `?` operator", expr.span),
            ExprKind::Array(_) | ExprKind::ArrayRepeat { .. } => {
                unsupported("array literals", expr.span)
            }
            ExprKind::StructLiteral { .. } => unsupported("struct literals", expr.span),
            ExprKind::Lambda { .. } => unsupported("lambdas", expr.span),
            ExprKind::Paren(inner) => self.compile_expr(inner, hint),
            ExprKind::UnsafeBlock(block) => {
                self.compile_block(block)?;
                Ok(CValue::unit())
            }
            ExprKind::Error => unsupported("erroneous expressions", expr.span),
        }
    }

    fn compile_int_literal(
        &mut self,
        raw: &str,
        hint: Option<CgTy>,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let (value, suffix) = parse_int_literal(raw).ok_or_else(|| {
            Diagnostic::error("E1004", format!("invalid integer literal `{raw}`"), span)
        })?;
        let ty = match suffix {
            Some(ty) => ty,
            None => match hint {
                Some(CgTy::Int(ty)) => ty,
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

    fn compile_path(&mut self, path: &ast::Path, span: Span) -> GResult<CValue<'ctx>> {
        if path.segments.len() != 1 {
            return unsupported("module paths", span);
        }
        let name = &path.segments[0].name;
        let Some(slot) = self.lookup_var(name) else {
            return error_at("E3001", format!("undefined name `{name}`"), span);
        };
        let loaded = self
            .builder
            .build_load(
                self.llvm_basic(slot.ty).expect("basic type"),
                slot.ptr,
                name,
            )
            .expect("load local");
        let value = CValue {
            ty: slot.ty,
            val: Some(loaded),
            owned: false,
        };
        Ok(if slot.ty == CgTy::Str {
            let retained = self
                .call_runtime_value("tess_str_retain", &[loaded])
                .expect("retain string");
            CValue::string(retained.into_pointer_value(), true)
        } else {
            value
        })
    }

    fn compile_call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        let ExprKind::Path(path) = &callee.kind else {
            return unsupported("indirect calls", span);
        };
        if path.segments.len() != 1 {
            return unsupported("standard-library calls", span);
        }
        let name = path.segments[0].name.as_str();

        match name {
            "print" | "eprint" | "eprintln" => return self.compile_print(name, args, span),
            "format" => return self.compile_format(args, span),
            "panic" => return self.compile_panic(args, span),
            "assert" => return self.compile_assert(args, span),
            _ => {}
        }

        let Some(sig) = self.sigs.get(&mangle(name)).cloned() else {
            return error_at("E3001", format!("undefined function `{name}`"), span);
        };
        if sig.params.len() != args.len() {
            return error_at(
                "E4002",
                format!(
                    "`{name}` expects {} argument(s), found {}",
                    sig.params.len(),
                    args.len()
                ),
                span,
            );
        }

        let mut values = Vec::with_capacity(args.len());
        for (arg, expected) in args.iter().zip(sig.params.iter()) {
            let value = self.compile_expr(arg, Some(*expected))?;
            let value = self.coerce(value, *expected, arg.span)?;
            values.push(self.ensure_owned(value, *expected));
        }

        let function = *self.functions.get(&sig.name).expect("function declared");
        let meta: Vec<BasicMetadataValueEnum<'ctx>> =
            values.iter().map(|value| value.basic().into()).collect();
        let call = self
            .builder
            .build_call(function, &meta, "call")
            .expect("build function call");

        for value in values {
            self.release_temp(value);
        }

        match call.try_as_basic_value() {
            ValueKind::Basic(value) => match sig.ret {
                CgTy::Str => Ok(CValue::string(value.into_pointer_value(), true)),
                CgTy::Bool => Ok(CValue::boolean(value.into_int_value())),
                CgTy::Int(ty) => Ok(CValue::int(ty, value.into_int_value())),
                CgTy::Unit => Ok(CValue::unit()),
            },
            ValueKind::Instruction(_) => Ok(CValue::unit()),
        }
    }

    fn compile_print(&mut self, name: &str, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.len() != 1 {
            return error_at("E4002", format!("`{name}` expects 1 argument"), span);
        }
        let value = self.compile_expr(&args[0], Some(CgTy::Str))?;
        if value.ty != CgTy::Str {
            return error_at("E4001", "`print` expects a String", args[0].span);
        }
        let value = self.ensure_owned(value, CgTy::Str);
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
                "`format` requires a string literal template in M2",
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
            CgTy::Str => Ok(value),
            CgTy::Int(_) => {
                let value = self.coerce(value, CgTy::Int(IntTy::I64), argument.span)?;
                let string = self
                    .call_runtime_value("tess_i64_to_str", &[value.basic()])
                    .expect("int to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            CgTy::Bool => {
                let widened = self
                    .builder
                    .build_int_z_extend(value.int_value(), self.context.i32_type(), "bool.i32")
                    .expect("widen bool");
                let string = self
                    .call_runtime_value("tess_bool_to_str", &[widened.into()])
                    .expect("bool to string");
                Ok(CValue::string(string.into_pointer_value(), true))
            }
            CgTy::Unit => error_at("E4001", "cannot format a Unit value", argument.span),
        }
    }

    fn compile_panic(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.len() != 1 {
            return error_at("E4002", "`panic` expects 1 argument", span);
        }
        let value = self.compile_expr(&args[0], Some(CgTy::Str))?;
        if value.ty != CgTy::Str {
            return error_at("E4001", "`panic` expects a String", args[0].span);
        }
        let value = self.ensure_owned(value, CgTy::Str);
        self.call_runtime_void("tess_panic", &[value.basic()]);
        self.builder
            .build_unreachable()
            .expect("unreachable after panic");
        Ok(CValue::unit())
    }

    fn compile_assert(&mut self, args: &[Expr], span: Span) -> GResult<CValue<'ctx>> {
        if args.len() != 1 {
            return error_at("E4002", "`assert` expects 1 argument", span);
        }
        let condition = self.compile_expr(&args[0], Some(CgTy::Bool))?;
        if condition.ty != CgTy::Bool {
            return error_at("E4001", "`assert` expects a Bool", args[0].span);
        }

        let ok_bb = self.append_block("assert.ok");
        let fail_bb = self.append_block("assert.fail");
        self.builder
            .build_conditional_branch(condition.int_value(), ok_bb, fail_bb)
            .expect("branch on assertion");

        self.builder.position_at_end(fail_bb);
        let message = self.emit_string_literal("assertion failed");
        self.call_runtime_void("tess_panic", &[message.basic()]);
        self.builder
            .build_unreachable()
            .expect("unreachable after assert");

        self.builder.position_at_end(ok_bb);
        Ok(CValue::unit())
    }

    fn compile_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        let receiver_value = self.compile_expr(receiver, None)?;

        match (receiver_value.ty, method) {
            (CgTy::Str, "len") if args.is_empty() => {
                let length = self
                    .call_runtime_value("tess_str_len", &[receiver_value.basic()])
                    .expect("string length");
                self.release_temp(receiver_value);
                Ok(CValue::int(IntTy::I64, length.into_int_value()))
            }
            (CgTy::Str, "contains" | "starts_with" | "ends_with") if args.len() == 1 => {
                let needle = self.compile_expr(&args[0], Some(CgTy::Str))?;
                if needle.ty != CgTy::Str {
                    return error_at("E4001", "string predicate expects a String", args[0].span);
                }
                let needle = self.ensure_owned(needle, CgTy::Str);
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
            (CgTy::Str, "trim" | "to_upper" | "to_lower") if args.is_empty() => {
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
            (CgTy::Str, "to_string") if args.is_empty() => Ok(receiver_value),
            (CgTy::Int(_), "to_string") if args.is_empty() => {
                let value = self.coerce(receiver_value, CgTy::Int(IntTy::I64), receiver.span)?;
                let result = self
                    .call_runtime_value("tess_i64_to_str", &[value.basic()])
                    .expect("int to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            (CgTy::Bool, "to_string") if args.is_empty() => {
                let widened = self
                    .builder
                    .build_int_z_extend(
                        receiver_value.int_value(),
                        self.context.i32_type(),
                        "bool.i32",
                    )
                    .expect("widen bool");
                let result = self
                    .call_runtime_value("tess_bool_to_str", &[widened.into()])
                    .expect("bool to string");
                Ok(CValue::string(result.into_pointer_value(), true))
            }
            _ => unsupported(&format!("String/Int method `{method}`"), span),
        }
    }

    fn compile_unary(
        &mut self,
        op: UnaryOp,
        operand: &Expr,
        span: Span,
        hint: Option<CgTy>,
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
                                Some(CgTy::Int(ty)) => ty,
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
                let CgTy::Int(ty) = value.ty else {
                    return error_at("E4008", "unary `-` requires an integer", operand.span);
                };
                let zero = self.int_type(ty).const_zero();
                self.checked_int_op(CValue::int(ty, zero), value, ty, CheckedOp::Sub, span)
            }
            UnaryOp::Not => {
                let value = self.compile_expr(operand, Some(CgTy::Bool))?;
                if value.ty != CgTy::Bool {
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
                if !matches!(value.ty, CgTy::Int(_)) {
                    return error_at("E4008", "bitwise `~` requires an integer", operand.span);
                }
                let negated = self
                    .builder
                    .build_not(value.int_value(), "bitnot")
                    .expect("bitwise not");
                Ok(CValue {
                    ty: value.ty,
                    val: Some(negated.into()),
                    owned: false,
                })
            }
            UnaryOp::Ref { .. } => unsupported("borrow expressions", span),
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
        let right_value = self.compile_expr(right, Some(left_value.ty))?;
        let right_value = self.coerce(right_value, left_value.ty, right.span)?;
        self.compile_binary_values(left_value, right_value, op, span)
    }

    fn compile_binary_values(
        &mut self,
        left: CValue<'ctx>,
        right: CValue<'ctx>,
        op: BinaryOp,
        span: Span,
    ) -> GResult<CValue<'ctx>> {
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let CgTy::Int(ty) = left.ty else {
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
            BinaryOp::Eq | BinaryOp::Ne => match left.ty {
                CgTy::Int(_) | CgTy::Bool => {
                    let predicate = if matches!(op, BinaryOp::Eq) {
                        IntPredicate::EQ
                    } else {
                        IntPredicate::NE
                    };
                    let result = self
                        .builder
                        .build_int_compare(predicate, left.int_value(), right.int_value(), "cmp")
                        .expect("compare");
                    Ok(CValue::boolean(result))
                }
                CgTy::Str => {
                    let result = self
                        .call_runtime_value("tess_str_eq", &[left.basic(), right.basic()])
                        .expect("string equality");
                    self.release_temp(left);
                    self.release_temp(right);
                    let is_equal = self.i32_to_bool(result);
                    if matches!(op, BinaryOp::Eq) {
                        Ok(CValue::boolean(is_equal))
                    } else {
                        let negated = self
                            .builder
                            .build_not(is_equal, "ne")
                            .expect("negate equality");
                        Ok(CValue::boolean(negated))
                    }
                }
                _ => error_at("E4008", "comparison requires Int, Bool or String", span),
            },
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => match left.ty {
                CgTy::Int(int) => {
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
                CgTy::Str => {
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
                if !matches!(left.ty, CgTy::Int(_)) {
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
                        matches!(left.ty, CgTy::Int(int) if int.is_signed()),
                        "shr",
                    ),
                    _ => unreachable!(),
                }
                .expect("bitwise operation");
                Ok(CValue {
                    ty: left.ty,
                    val: Some(result.into()),
                    owned: false,
                })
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
        let left_value = self.compile_expr(left, Some(CgTy::Bool))?;
        if left_value.ty != CgTy::Bool {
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
        let right_value = self.compile_expr(right, Some(CgTy::Bool))?;
        if right_value.ty != CgTy::Bool {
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
        Ok(CValue {
            ty: CgTy::Bool,
            val: Some(phi.as_basic_value()),
            owned: false,
        })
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
        let (CgTy::Int(from), CgTy::Int(to)) = (value.ty, destination) else {
            return unsupported("casts between non-integer types", span);
        };
        if from == to {
            return Ok(value);
        }

        let from_bits = self.int_type(from).get_bit_width();
        let to_bits = self.int_type(to).get_bit_width();
        let destination_ty = self.int_type(to);

        if to_bits < from_bits && !unchecked {
            self.check_range(value.int_value(), from, to)?;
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
            // Same width, different signedness: reinterpret the bits.
            Ok(value.int_value())
        }
        .expect("cast");
        Ok(CValue::int(to, casted))
    }

    /// Range-check a narrowing `as` conversion. Bounds are materialised in the
    /// source type; widening (or same-width reinterpretation) is unchecked.
    fn check_range(&mut self, value: IntValue<'ctx>, from: IntTy, to: IntTy) -> GResult<()> {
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
        self.call_runtime_void("tess_panic_overflow", &[]);
        self.builder.build_unreachable().expect("unreachable");
        self.builder.position_at_end(ok_bb);
        Ok(())
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    fn ptr_type(&self) -> inkwell::types::PointerType<'ctx> {
        self.context.ptr_type(AddressSpace::default())
    }

    fn llvm_basic(&self, ty: CgTy) -> Option<BasicTypeEnum<'ctx>> {
        Some(match ty {
            CgTy::Unit => return None,
            CgTy::Bool => self.context.bool_type().as_basic_type_enum(),
            CgTy::Int(int) => self.int_type(int).as_basic_type_enum(),
            CgTy::Str => self.ptr_type().as_basic_type_enum(),
        })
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

    fn entry_alloca(&mut self, ty: CgTy, name: &str) -> PointerValue<'ctx> {
        let basic = self.llvm_basic(ty).expect("allocatable type");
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
            .find_map(|scope| scope.vars.get(name).copied())
    }

    fn coerce(&mut self, value: CValue<'ctx>, to: CgTy, span: Span) -> GResult<CValue<'ctx>> {
        if value.ty == to {
            return Ok(value);
        }
        match (value.ty, to) {
            (CgTy::Int(from), CgTy::Int(target)) => {
                let value_ty = value.int_value();
                let target_ty = self.int_type(target);
                let from_bits = self.int_type(from).get_bit_width();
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
                Ok(CValue::int(target, casted))
            }
            _ => error_at(
                "E4001",
                format!("expected `{to}`, found `{}`", value.ty),
                span,
            ),
        }
    }

    fn ensure_owned(&mut self, value: CValue<'ctx>, ty: CgTy) -> CValue<'ctx> {
        if ty == CgTy::Str && !value.owned {
            let retained = self
                .call_runtime_value("tess_str_retain", &[value.basic()])
                .expect("retain string");
            CValue::string(retained.into_pointer_value(), true)
        } else {
            value
        }
    }

    fn release_temp(&mut self, value: CValue<'ctx>) {
        if value.ty == CgTy::Str && value.owned {
            self.call_runtime_void("tess_str_release", &[value.basic()]);
        }
    }

    fn emit_release_scope(&mut self, index: usize) {
        let Some(scope) = self.scopes.get(index) else {
            return;
        };
        let slots: Vec<VarSlot<'ctx>> = scope
            .vars
            .values()
            .copied()
            .filter(|slot| slot.ty == CgTy::Str)
            .collect();
        for slot in slots {
            let loaded = self
                .builder
                .build_load(self.ptr_type(), slot.ptr, "drop")
                .expect("load string to release");
            self.call_runtime_void("tess_str_release", &[loaded]);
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

    fn emit_default_return(&mut self, ret: CgTy) {
        match ret {
            CgTy::Unit => {
                self.builder.build_return(None).expect("default return");
            }
            CgTy::Bool => {
                let value = self.context.bool_type().const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default bool return");
            }
            CgTy::Int(ty) => {
                let value = self.int_type(ty).const_zero();
                self.builder
                    .build_return(Some(&value))
                    .expect("default int return");
            }
            CgTy::Str => {
                let value = self.ptr_type().const_null();
                self.builder
                    .build_return(Some(&value))
                    .expect("default string return");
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
        let function = *self.runtime.get(name).expect("runtime function declared");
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
        let function = *self.runtime.get(name).expect("runtime function declared");
        let args: Vec<BasicMetadataValueEnum<'ctx>> =
            args.iter().map(|value| (*value).into()).collect();
        self.builder
            .build_call(function, &args, "")
            .expect("runtime call");
    }
}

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

fn mangle(name: &str) -> String {
    format!("tess_fn_{name}")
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
