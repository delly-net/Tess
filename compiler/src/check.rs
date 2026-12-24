//! M1 semantic analysis: name resolution, Hindley–Milner style inference,
//! generics/trait bounds, match exhaustiveness and a conservative
//! mutability/borrow pass.
//!
//! Diagnostics use the E3xxx (names), E4xxx (types), E5xxx (borrow/mutability)
//! and E6xxx (exhaustiveness) ranges defined in §7.1 of the specification.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::ty::{FloatTy, IntTy, Ty};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Run M1 semantic checks over a parsed program.
pub fn check_program(program: &Program) -> Vec<Diagnostic> {
    check_program_typed(program).0
}

/// Expression types recovered by M1, keyed by the expression's source span.
///
/// Code generation reuses these instead of re-implementing type inference:
/// the checker already resolved every expression against the full prelude,
/// generics and trait bounds.
#[derive(Debug, Clone, Default)]
pub struct TypeTable {
    expr_types: HashMap<(u32, u32), Ty>,
}

impl TypeTable {
    fn key(span: Span) -> (u32, u32) {
        (span.start.offset as u32, span.end.offset as u32)
    }

    /// Resolved type recorded for `expr`, if the checker visited it.
    pub fn get(&self, expr: &Expr) -> Option<Ty> {
        self.expr_types.get(&Self::key(expr.span)).cloned()
    }

    pub fn get_span(&self, span: Span) -> Option<Ty> {
        self.expr_types.get(&Self::key(span)).cloned()
    }

    pub fn len(&self) -> usize {
        self.expr_types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.expr_types.is_empty()
    }
}

/// Run M1 semantic checks and return both diagnostics and the expression type
/// table used by M3 code generation.
pub fn check_program_typed(program: &Program) -> (Vec<Diagnostic>, TypeTable) {
    check_program_typed_with(program, &std::collections::HashSet::new())
}

/// Like [`check_program_typed`], but skips the bodies of compiler-generated
/// extern declarations (M12 plugin bridges). The signatures are still
/// registered so calls to them type-check.
pub fn check_program_typed_with(
    program: &Program,
    externs: &std::collections::HashSet<String>,
) -> (Vec<Diagnostic>, TypeTable) {
    let mut checker = Checker::new();
    checker.externs = externs.clone();
    checker.collect(program);
    checker.check_items(program);

    let mut table = HashMap::new();
    for (span, ty) in std::mem::take(&mut checker.recorded) {
        let resolved = checker.resolve(&ty);
        if !matches!(resolved, Ty::Var(_) | Ty::Error) {
            table.insert(TypeTable::key(span), resolved);
        }
    }

    let mut diagnostics = checker.diagnostics;
    diagnostics.sort_by(|a, b| {
        (a.span.start.line, a.span.start.column, a.code, &a.message).cmp(&(
            b.span.start.line,
            b.span.start.column,
            b.code,
            &b.message,
        ))
    });
    diagnostics.dedup();
    (diagnostics, TypeTable { expr_types: table })
}

// ---------------------------------------------------------------------------
// Collected program environment
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeKind {
    Struct,
    Enum,
    Trait,
}

#[derive(Debug, Clone)]
struct FieldInfo {
    name: String,
    ty: Ty,
    mutable: bool,
    visibility: Visibility,
    has_default: bool,
}

#[derive(Debug, Clone)]
struct StructInfo {
    generics: Vec<String>,
    fields: Vec<FieldInfo>,
}

#[derive(Debug, Clone)]
struct VariantInfo {
    name: String,
    payload: Vec<Ty>,
}

#[derive(Debug, Clone)]
struct EnumInfo {
    generics: Vec<String>,
    variants: Vec<VariantInfo>,
}

#[derive(Debug, Clone)]
struct ParamInfo {
    name: String,
    ty: Ty,
}

#[derive(Debug, Clone)]
struct FnInfo {
    generics: Vec<String>,
    bounds: HashMap<String, Vec<String>>,
    params: Vec<ParamInfo>,
    ret: Ty,
    span: Span,
    visibility: Visibility,
    /// `extern fn` system-library declaration (v0.6.1): calls must be inside
    /// an `unsafe` block and lower to the bare C symbol name.
    is_extern: bool,
}

#[derive(Debug, Clone)]
struct MethodDef {
    name: String,
    info: FnInfo,
    self_ty: Ty,
    visibility: Visibility,
    trait_impl: bool,
}

#[derive(Debug, Clone)]
struct ImplInfo {
    self_name: String,
    /// Resolved self-type pattern (`Box<T>` for `impl<T> Box<T>`) v0.5 M23C
    /// 34th slice. Used to bind impl-level type parameters from a receiver.
    self_ty: Ty,
    /// Impl-level type parameters, in declaration order.
    generics: Vec<String>,
    trait_name: Option<String>,
    /// Trait type arguments as written in the impl header (`Wrap<Int>` ->
    /// `[Int]`), used to instantiate trait default methods (v0.5 M23C 35th
    /// slice).
    trait_args: Vec<TypeExpr>,
    methods: Vec<MethodDef>,
}

#[derive(Debug, Clone)]
struct TraitInfo {
    generics: Vec<String>,
    bounds: HashMap<String, Vec<String>>,
    methods: Vec<MethodDef>,
    /// Default method bodies in declaration order (v0.5 M23C 35th slice).
    defaults: Vec<(String, Block)>,
}

/// Result of resolving an instance method with impl-level generics (v0.5
/// M23C 34th slice).
enum MethodLookup {
    Found {
        def: MethodDef,
        subst: HashMap<String, Ty>,
        impl_generic_count: usize,
    },
    Ambiguous,
    Missing,
}

#[derive(Debug, Clone)]
struct Var {
    ty: Ty,
    mutable: bool,
}

/// A borrow that outlives the call that created it because it was stored in a
/// local binding. Borrows may not escape a call (§6.2 rule 2); such bindings
/// already report E5003, but tracking them lets later borrows of the same place
/// report a cross-statement E5001 conflict until the binding's scope ends.
#[derive(Debug, Clone)]
struct ActiveBorrow {
    key: String,
    mutable: bool,
    depth: usize,
}

struct FnCtx {
    return_ty: Ty,
    self_ty: Option<Ty>,
    generics: Vec<String>,
    bounds: HashMap<String, Vec<String>>,
    scopes: Vec<HashMap<String, Var>>,
    loop_depth: usize,
    borrows: Vec<ActiveBorrow>,
}

// ---------------------------------------------------------------------------
// Inference engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarKind {
    Plain,
    IntLit,
    FloatLit,
}

struct Infer {
    subst: Vec<Option<Ty>>,
    kinds: Vec<VarKind>,
    spans: Vec<Span>,
    must: Vec<bool>,
}

impl Infer {
    fn new() -> Self {
        Self {
            subst: Vec::new(),
            kinds: Vec::new(),
            spans: Vec::new(),
            must: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.subst.len()
    }

    fn fresh(&mut self, kind: VarKind, span: Span, must: bool) -> Ty {
        let id = self.subst.len() as u32;
        self.subst.push(None);
        self.kinds.push(kind);
        self.spans.push(span);
        self.must.push(must);
        Ty::Var(id)
    }

    fn shallow(&self, ty: &Ty) -> Ty {
        let mut current = ty.clone();
        loop {
            match current {
                Ty::Var(id) => match self.subst.get(id as usize).and_then(|s| s.clone()) {
                    Some(next) => current = next,
                    None => return Ty::Var(id),
                },
                other => return other,
            }
        }
    }

    fn resolve(&self, ty: &Ty) -> Ty {
        let ty = self.shallow(ty);
        match ty {
            Ty::Array(inner) => Ty::Array(Box::new(self.resolve(&inner))),
            Ty::ArrayN(inner, len) => Ty::ArrayN(Box::new(self.resolve(&inner)), len),
            Ty::Option(inner) => Ty::Option(Box::new(self.resolve(&inner))),
            Ty::Result(ok, err) => {
                Ty::Result(Box::new(self.resolve(&ok)), Box::new(self.resolve(&err)))
            }
            Ty::Ref { mutable, inner } => Ty::Ref {
                mutable,
                inner: Box::new(self.resolve(&inner)),
            },
            Ty::Fn(params, ret) => Ty::Fn(
                params.iter().map(|p| self.resolve(p)).collect(),
                Box::new(self.resolve(&ret)),
            ),
            Ty::Struct(name, args) => {
                Ty::Struct(name, args.iter().map(|a| self.resolve(a)).collect())
            }
            Ty::Enum(name, args) => Ty::Enum(name, args.iter().map(|a| self.resolve(a)).collect()),
            other => other,
        }
    }

    /// Kind of the unbound variable that `id` resolves to, if it is still
    /// unbound. Used to default integer/float literals before bound checks.
    fn unresolved_kind(&self, id: u32) -> Option<VarKind> {
        match self.shallow(&Ty::Var(id)) {
            Ty::Var(root) => self.kinds.get(root as usize).copied(),
            _ => None,
        }
    }

    fn occurs(&self, var: u32, ty: &Ty) -> bool {
        match self.shallow(ty) {
            Ty::Var(id) => id == var,
            Ty::Array(inner) | Ty::ArrayN(inner, _) | Ty::Option(inner) => self.occurs(var, &inner),
            Ty::Result(a, b) => self.occurs(var, &a) || self.occurs(var, &b),
            Ty::Ref { inner, .. } => self.occurs(var, &inner),
            Ty::Fn(params, ret) => {
                params.iter().any(|p| self.occurs(var, p)) || self.occurs(var, &ret)
            }
            Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().any(|a| self.occurs(var, a)),
            _ => false,
        }
    }

    fn merge_kinds(a: VarKind, b: VarKind) -> Option<VarKind> {
        match (a, b) {
            (VarKind::Plain, other) | (other, VarKind::Plain) => Some(other),
            (x, y) if x == y => Some(x),
            _ => None,
        }
    }

    fn link_vars(&mut self, x: u32, y: u32) -> Result<bool, ()> {
        let Some(kind) = Self::merge_kinds(self.kinds[x as usize], self.kinds[y as usize]) else {
            return Ok(false);
        };
        self.kinds[x as usize] = kind;
        self.kinds[y as usize] = kind;
        self.must[y as usize] |= self.must[x as usize];
        self.subst[x as usize] = Some(Ty::Var(y));
        Ok(true)
    }

    fn bind(&mut self, var: u32, ty: &Ty) -> Result<bool, ()> {
        if self.occurs(var, ty) {
            return Ok(false);
        }
        match self.kinds[var as usize] {
            VarKind::IntLit => {
                if !matches!(self.shallow(ty), Ty::Int(_)) {
                    return Ok(false);
                }
            }
            VarKind::FloatLit => {
                if !matches!(self.shallow(ty), Ty::Float(_)) {
                    return Ok(false);
                }
            }
            VarKind::Plain => {}
        }
        self.subst[var as usize] = Some(ty.clone());
        Ok(true)
    }

    fn unify(&mut self, a: &Ty, b: &Ty) -> Result<bool, ()> {
        let a = self.shallow(a);
        let b = self.shallow(b);
        match (a, b) {
            (Ty::Error, _) | (_, Ty::Error) => Ok(true),
            (Ty::Var(x), Ty::Var(y)) if x == y => Ok(true),
            (Ty::Var(x), Ty::Var(y)) => self.link_vars(x, y),
            (Ty::Var(x), other) => self.bind(x, &other),
            (other, Ty::Var(y)) => self.bind(y, &other),
            (Ty::Unit, Ty::Unit)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Char, Ty::Char)
            | (Ty::String, Ty::String) => Ok(true),
            (Ty::Int(x), Ty::Int(y)) => Ok(x == y),
            (Ty::Float(x), Ty::Float(y)) => Ok(x == y),
            (Ty::Array(x), Ty::Array(y)) => self.unify(&x, &y),
            (Ty::ArrayN(x, n), Ty::ArrayN(y, m)) => {
                if n == m {
                    self.unify(&x, &y)
                } else {
                    Ok(false)
                }
            }
            (Ty::Option(x), Ty::Option(y)) => self.unify(&x, &y),
            (Ty::Result(a1, b1), Ty::Result(a2, b2)) => {
                if self.unify(&a1, &a2)? {
                    self.unify(&b1, &b2)
                } else {
                    Ok(false)
                }
            }
            (
                Ty::Ref {
                    mutable: m1,
                    inner: i1,
                },
                Ty::Ref {
                    mutable: m2,
                    inner: i2,
                },
            ) => {
                if m1 == m2 {
                    self.unify(&i1, &i2)
                } else {
                    Ok(false)
                }
            }
            (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
                if p1.len() != p2.len() {
                    return Ok(false);
                }
                for (x, y) in p1.iter().zip(p2.iter()) {
                    if !self.unify(x, y)? {
                        return Ok(false);
                    }
                }
                self.unify(&r1, &r2)
            }
            (Ty::Struct(n1, a1), Ty::Struct(n2, a2)) => {
                if n1 != n2 || a1.len() != a2.len() {
                    return Ok(false);
                }
                for (x, y) in a1.iter().zip(a2.iter()) {
                    if !self.unify(x, y)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Ty::Enum(n1, a1), Ty::Enum(n2, a2)) => {
                if n1 != n2 || a1.len() != a2.len() {
                    return Ok(false);
                }
                for (x, y) in a1.iter().zip(a2.iter()) {
                    if !self.unify(x, y)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Ty::Generic(x), Ty::Generic(y)) => Ok(x == y),
            _ => Ok(false),
        }
    }
}

// ---------------------------------------------------------------------------
// Checker
// ---------------------------------------------------------------------------

struct Checker {
    structs: HashMap<String, StructInfo>,
    enums: HashMap<String, EnumInfo>,
    traits: HashMap<String, TraitInfo>,
    impls: Vec<ImplInfo>,
    functions: HashMap<String, FnInfo>,
    consts: HashMap<String, Ty>,
    alias_asts: HashMap<String, TypeExpr>,
    type_kinds: HashMap<String, TypeKind>,
    decl_generics: HashMap<String, Vec<String>>,
    imports: HashMap<String, String>,
    modules: HashMap<String, HashMap<String, FnInfo>>,
    diagnostics: Vec<Diagnostic>,
    infer: Infer,
    ctx: Option<FnCtx>,
    /// Canonical module key of the declaration currently being checked
    /// ("" for the root module), used for cross-module `pub` checks.
    current_module: String,
    /// Every expression type encountered during checking, resolved on exit.
    recorded: Vec<(Span, Ty)>,
    /// Compiler-generated extern functions whose empty bodies must be skipped.
    externs: std::collections::HashSet<String>,
    /// Nesting depth of `unsafe { ... }` blocks; the M21 memory intrinsics are
    /// only available while this is non-zero.
    unsafe_depth: usize,
}

impl Checker {
    fn new() -> Self {
        let mut checker = Self {
            structs: HashMap::new(),
            enums: HashMap::new(),
            traits: HashMap::new(),
            impls: Vec::new(),
            functions: HashMap::new(),
            consts: HashMap::new(),
            alias_asts: HashMap::new(),
            type_kinds: HashMap::new(),
            decl_generics: HashMap::new(),
            imports: HashMap::new(),
            modules: HashMap::new(),
            diagnostics: Vec::new(),
            infer: Infer::new(),
            ctx: None,
            current_module: String::new(),
            recorded: Vec::new(),
            externs: std::collections::HashSet::new(),
            unsafe_depth: 0,
        };
        checker.install_prelude();
        checker
    }

    // -----------------------------------------------------------------------
    // Prelude
    // -----------------------------------------------------------------------

    fn install_prelude(&mut self) {
        let error_ty = Ty::Struct("Error".to_string(), vec![]);
        self.structs.insert(
            "Error".to_string(),
            StructInfo {
                generics: vec![],
                fields: vec![
                    FieldInfo {
                        name: "code".to_string(),
                        ty: Ty::int_default(),
                        mutable: false,
                        visibility: Visibility::Public,
                        has_default: false,
                    },
                    FieldInfo {
                        name: "message".to_string(),
                        ty: Ty::String,
                        mutable: false,
                        visibility: Visibility::Public,
                        has_default: false,
                    },
                ],
            },
        );
        self.type_kinds
            .insert("Error".to_string(), TypeKind::Struct);

        self.structs.insert(
            "Output".to_string(),
            StructInfo {
                generics: vec![],
                fields: vec![
                    FieldInfo {
                        name: "code".to_string(),
                        ty: Ty::int_default(),
                        mutable: false,
                        visibility: Visibility::Public,
                        has_default: false,
                    },
                    FieldInfo {
                        name: "stdout".to_string(),
                        ty: Ty::String,
                        mutable: false,
                        visibility: Visibility::Public,
                        has_default: false,
                    },
                    FieldInfo {
                        name: "stderr".to_string(),
                        ty: Ty::String,
                        mutable: false,
                        visibility: Visibility::Public,
                        has_default: false,
                    },
                ],
            },
        );
        self.type_kinds
            .insert("Output".to_string(), TypeKind::Struct);

        // M12: opaque `std::dynlib` module handle.
        self.structs.insert(
            "Module".to_string(),
            StructInfo {
                generics: vec![],
                fields: vec![FieldInfo {
                    name: "handle".to_string(),
                    ty: Ty::int_default(),
                    mutable: false,
                    visibility: Visibility::Public,
                    has_default: false,
                }],
            },
        );
        self.type_kinds
            .insert("Module".to_string(), TypeKind::Struct);

        self.impls.push(ImplInfo {
            self_name: "Error".to_string(),
            self_ty: error_ty.clone(),
            generics: vec![],
            trait_name: None,
            trait_args: vec![],
            methods: vec![MethodDef {
                name: "new".to_string(),
                visibility: Visibility::Public,
                trait_impl: false,
                info: FnInfo {
                    generics: vec![],
                    bounds: HashMap::new(),
                    params: vec![ParamInfo {
                        name: "message".to_string(),
                        ty: Ty::String,
                    }],
                    ret: error_ty.clone(),
                    span: Span::default(),
                    visibility: Visibility::Public,
                    is_extern: false,
                },
                self_ty: error_ty,
            }],
        });

        let unit = Ty::Unit;
        let string = Ty::String;
        let int = Ty::int_default();
        let bool_ty = Ty::Bool;
        let string_array = Ty::Array(Box::new(Ty::String));
        let byte_array = Ty::Array(Box::new(Ty::Int(IntTy::U8)));

        self.functions.insert(
            "print".to_string(),
            simple_fn(vec![string.clone()], unit.clone()),
        );
        self.functions.insert(
            "eprint".to_string(),
            simple_fn(vec![string.clone()], unit.clone()),
        );
        self.functions.insert(
            "eprintln".to_string(),
            simple_fn(vec![string.clone()], unit.clone()),
        );
        self.functions.insert(
            "panic".to_string(),
            simple_fn(vec![string.clone()], unit.clone()),
        );
        self.functions.insert(
            "assert".to_string(),
            simple_fn(vec![bool_ty.clone(), string.clone()], unit.clone()),
        );

        // M21A: unsafe memory intrinsics. They are ordinary prelude functions
        // for typing purposes and are rejected outside `unsafe` by
        // `infer_path_call`/`infer_path_value`.
        for (name, params, ret) in unsafe_builtin_signatures(&int, &unit) {
            self.functions.insert(name, simple_fn(params, ret));
        }

        let mut cli = HashMap::new();
        cli.insert("args".to_string(), simple_fn(vec![], string_array.clone()));
        cli.insert(
            "env".to_string(),
            simple_fn(vec![string.clone()], Ty::Option(Box::new(Ty::String))),
        );
        cli.insert(
            "exit".to_string(),
            simple_fn(vec![int.clone()], unit.clone()),
        );
        self.modules.insert("std::cli".to_string(), cli);

        let error = Ty::Struct("Error".to_string(), vec![]);
        let result_unit = Ty::Result(Box::new(Ty::Unit), Box::new(error.clone()));
        let result_string = Ty::Result(Box::new(Ty::String), Box::new(error.clone()));
        let result_strings = Ty::Result(Box::new(string_array.clone()), Box::new(error.clone()));
        let mut fs = HashMap::new();
        fs.insert(
            "read_text".to_string(),
            simple_fn(vec![string.clone()], result_string),
        );
        fs.insert(
            "write_text".to_string(),
            simple_fn(vec![string.clone(), string.clone()], result_unit.clone()),
        );
        // M23B: binary output for the bootstrap compiler's object writer.
        fs.insert(
            "write_bytes".to_string(),
            simple_fn(vec![string.clone(), byte_array], result_unit.clone()),
        );
        fs.insert(
            "copy".to_string(),
            simple_fn(vec![string.clone(), string.clone()], result_unit.clone()),
        );
        fs.insert(
            "exists".to_string(),
            simple_fn(vec![string.clone()], bool_ty.clone()),
        );
        fs.insert(
            "is_dir".to_string(),
            simple_fn(vec![string.clone()], bool_ty.clone()),
        );
        fs.insert(
            "mkdir".to_string(),
            simple_fn(vec![string.clone()], result_unit.clone()),
        );
        fs.insert(
            "remove".to_string(),
            simple_fn(vec![string.clone()], result_unit.clone()),
        );
        fs.insert(
            "list_dir".to_string(),
            simple_fn(vec![string.clone()], result_strings),
        );
        self.modules.insert("std::fs".to_string(), fs);

        let mut io = HashMap::new();
        io.insert(
            "read_line".to_string(),
            simple_fn(
                vec![],
                Ty::Result(Box::new(Ty::String), Box::new(error.clone())),
            ),
        );
        let result_int = Ty::Result(Box::new(int.clone()), Box::new(error.clone()));
        io.insert("stdin".to_string(), simple_fn(vec![], result_int.clone()));
        io.insert("stdout".to_string(), simple_fn(vec![], result_int.clone()));
        io.insert("stderr".to_string(), simple_fn(vec![], result_int));
        io.insert(
            "write".to_string(),
            simple_fn(vec![int.clone(), string.clone()], result_unit.clone()),
        );
        io.insert(
            "flush".to_string(),
            simple_fn(vec![int.clone()], result_unit.clone()),
        );
        self.modules.insert("std::io".to_string(), io);

        let output = Ty::Struct("Output".to_string(), vec![]);
        let mut process = HashMap::new();
        process.insert(
            "run".to_string(),
            simple_fn(
                vec![string.clone(), string_array.clone()],
                Ty::Result(Box::new(output), Box::new(error.clone())),
            ),
        );
        process.insert(
            "spawn".to_string(),
            simple_fn(vec![string.clone(), string_array.clone()], int.clone()),
        );
        process.insert(
            "poll".to_string(),
            simple_fn(vec![int.clone(), int.clone()], int.clone()),
        );
        process.insert(
            "read".to_string(),
            simple_fn(vec![int.clone(), int.clone()], string.clone()),
        );
        process.insert(
            "write".to_string(),
            simple_fn(vec![int.clone(), string.clone()], int.clone()),
        );
        process.insert(
            "wait".to_string(),
            simple_fn(vec![int.clone()], int.clone()),
        );
        process.insert(
            "close_stdin".to_string(),
            simple_fn(vec![int.clone()], unit.clone()),
        );
        process.insert(
            "stdin_read".to_string(),
            simple_fn(vec![int.clone()], string.clone()),
        );
        process.insert(
            "stdout_write".to_string(),
            simple_fn(vec![string.clone()], int.clone()),
        );
        self.modules.insert("std::process".to_string(), process);

        let mut path = HashMap::new();
        path.insert(
            "join".to_string(),
            simple_fn(vec![string.clone(), string.clone()], string.clone()),
        );
        path.insert(
            "basename".to_string(),
            simple_fn(vec![string.clone()], string.clone()),
        );
        path.insert(
            "dirname".to_string(),
            simple_fn(vec![string.clone()], string.clone()),
        );
        path.insert(
            "extension".to_string(),
            simple_fn(vec![string.clone()], Ty::Option(Box::new(Ty::String))),
        );
        self.modules.insert("std::path".to_string(), path);

        let module_ty = Ty::Struct("Module".to_string(), vec![]);
        let module_ref = Ty::Ref {
            mutable: false,
            inner: Box::new(module_ty.clone()),
        };
        let module_mut_ref = Ty::Ref {
            mutable: true,
            inner: Box::new(module_ty.clone()),
        };
        let mut dynlib = HashMap::new();
        dynlib.insert(
            "open".to_string(),
            simple_fn(
                vec![string.clone()],
                Ty::Result(Box::new(module_ty), Box::new(error.clone())),
            ),
        );
        dynlib.insert(
            "close".to_string(),
            simple_fn(vec![module_mut_ref], unit.clone()),
        );
        dynlib.insert(
            "abi_version".to_string(),
            simple_fn(
                vec![module_ref.clone()],
                Ty::Result(Box::new(int.clone()), Box::new(error.clone())),
            ),
        );
        dynlib.insert(
            "info".to_string(),
            simple_fn(
                vec![module_ref.clone()],
                Ty::Result(Box::new(string.clone()), Box::new(error.clone())),
            ),
        );
        dynlib.insert(
            "has_symbol".to_string(),
            simple_fn(
                vec![module_ref.clone(), string.clone()],
                Ty::Result(Box::new(bool_ty.clone()), Box::new(error.clone())),
            ),
        );
        dynlib.insert(
            "last_error".to_string(),
            simple_fn(vec![module_ref], string.clone()),
        );
        self.modules.insert("std::dynlib".to_string(), dynlib);

        let mut string_mod = HashMap::new();
        string_mod.insert(
            "byte_slice".to_string(),
            simple_fn(
                vec![string.clone(), int.clone(), int.clone()],
                string.clone(),
            ),
        );
        string_mod.insert(
            "byte_find".to_string(),
            simple_fn(vec![string.clone(), string.clone()], int.clone()),
        );
        string_mod.insert(
            "byte_at".to_string(),
            simple_fn(vec![string.clone(), int.clone()], int.clone()),
        );
        self.modules.insert("std::string".to_string(), string_mod);

        // `std::vec` (v0.5 M23C twenty-eighth slice): module-qualified forms of
        // the `[T]` extension methods. Signatures mirror `array_method` and are
        // generic over the element type; MIR lowering reuses the method path so
        // `vec::push(xs, v)` stays instruction-identical to `xs.push(v)`.
        let mut vec_mod = HashMap::new();
        let elem = Ty::Generic("T".to_string());
        let array_ty = Ty::Array(Box::new(elem.clone()));
        vec_mod.insert(
            "len".to_string(),
            generic_fn(vec!["T"], vec![array_ty.clone()], int.clone()),
        );
        vec_mod.insert(
            "push".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone(), elem.clone()],
                unit.clone(),
            ),
        );
        vec_mod.insert(
            "set".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone(), int.clone(), elem.clone()],
                unit.clone(),
            ),
        );
        vec_mod.insert(
            "pop".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone()],
                Ty::Option(Box::new(elem.clone())),
            ),
        );
        vec_mod.insert(
            "get".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone(), int.clone()],
                Ty::Option(Box::new(elem.clone())),
            ),
        );
        vec_mod.insert(
            "contains".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone(), elem.clone()],
                bool_ty.clone(),
            ),
        );
        vec_mod.insert(
            "slice".to_string(),
            generic_fn(
                vec!["T"],
                vec![array_ty.clone(), int.clone(), int.clone()],
                array_ty.clone(),
            ),
        );
        vec_mod.insert(
            "sort".to_string(),
            generic_fn(vec!["T"], vec![array_ty], unit.clone()),
        );
        self.modules.insert("std::vec".to_string(), vec_mod);

        // `std::map` (v0.5 M23C twenty-ninth slice): module-qualified calls on
        // the opaque `Map<K, V>` heap value. Signatures are generic over the
        // key/value types; MIR lowering validates the supported subset
        // (`Int`/`String` keys and scalar/`String` values) and fails closed
        // with `E4008` for everything else.
        let key = Ty::Generic("K".to_string());
        let val = Ty::Generic("V".to_string());
        let map_ty = Ty::Struct("Map".to_string(), vec![key.clone(), val.clone()]);
        let map_generics = vec!["K", "V"];
        let mut map_mod = HashMap::new();
        map_mod.insert(
            "new".to_string(),
            generic_fn(map_generics.clone(), Vec::new(), map_ty.clone()),
        );
        map_mod.insert(
            "insert".to_string(),
            generic_fn(
                map_generics.clone(),
                vec![map_ty.clone(), key.clone(), val.clone()],
                unit.clone(),
            ),
        );
        map_mod.insert(
            "get".to_string(),
            generic_fn(
                map_generics.clone(),
                vec![map_ty.clone(), key.clone()],
                Ty::Option(Box::new(val.clone())),
            ),
        );
        map_mod.insert(
            "remove".to_string(),
            generic_fn(
                map_generics.clone(),
                vec![map_ty.clone(), key.clone()],
                unit.clone(),
            ),
        );
        map_mod.insert(
            "len".to_string(),
            generic_fn(map_generics.clone(), vec![map_ty.clone()], int.clone()),
        );
        map_mod.insert(
            "keys".to_string(),
            generic_fn(
                map_generics,
                vec![map_ty],
                Ty::Array(Box::new(key)),
            ),
        );
        self.modules.insert("std::map".to_string(), map_mod);

        // `std::json` (v0.5 M23C thirty-second slice): the opaque `Json`
        // document value. The v0.5 surface is exactly `parse`/`stringify`;
        // `Json` cannot be constructed or inspected, so it is modelled as an
        // undeclared `Ty::Struct("Json", [])` like `Map`/`Module`.
        let json_ty = Ty::Struct("Json".to_string(), vec![]);
        let mut json_mod = HashMap::new();
        json_mod.insert(
            "parse".to_string(),
            simple_fn(
                vec![string.clone()],
                Ty::Result(Box::new(json_ty.clone()), Box::new(error.clone())),
            ),
        );
        json_mod.insert(
            "stringify".to_string(),
            simple_fn(vec![json_ty], string.clone()),
        );
        self.modules.insert("std::json".to_string(), json_mod);
    }

    // -----------------------------------------------------------------------
    // Collection pass
    // -----------------------------------------------------------------------

    fn collect(&mut self, program: &Program) {
        for decl in &program.decls {
            if let Decl::Import(import) = decl {
                if matches!(import.visibility, Visibility::Public) {
                    self.error(
                        "E3005",
                        "re-exporting imports is not supported in v0.4",
                        import.span,
                    );
                }
                if let Some(full) = import.module_full() {
                    if let Some(alias) = import.alias_name() {
                        self.imports.insert(alias.name.clone(), full);
                    }
                }
            }
        }

        for decl in &program.decls {
            match decl {
                Decl::Struct(item) => {
                    self.current_module = module_owner(&item.name.name);
                    let generics = generics_of(&item.generics);
                    self.register_type(&item.name, generics, TypeKind::Struct);
                }
                Decl::Enum(item) => {
                    let generics = generics_of(&item.generics);
                    self.register_type(&item.name, generics, TypeKind::Enum);
                }
                Decl::Trait(item) => {
                    let generics = generics_of(&item.generics);
                    self.register_type(&item.name, generics, TypeKind::Trait);
                }
                Decl::TypeAlias(item) => {
                    if !self.register_alias(&item.name) {
                        continue;
                    }
                    self.alias_asts
                        .insert(item.name.name.clone(), item.ty.clone());
                }
                _ => {}
            }
        }

        for decl in &program.decls {
            match decl {
                Decl::Struct(item) => {
                    let name = item.name.name.clone();
                    if self.type_kinds.get(&name) != Some(&TypeKind::Struct)
                        || self.structs.contains_key(&name)
                    {
                        continue;
                    }
                    let generics = self.decl_generics.get(&name).cloned().unwrap_or_default();
                    let mut fields = Vec::new();
                    for field in &item.fields {
                        let ty = self.resolve_type(&field.ty, &generics, None);
                        if ty.contains_ref() {
                            self.error(
                                "E5003",
                                "reference types are only allowed as function parameters",
                                field.ty.span,
                            );
                        }
                        fields.push(FieldInfo {
                            name: field.name.name.clone(),
                            ty,
                            mutable: field.mutable,
                            visibility: field.visibility,
                            has_default: field.default.is_some(),
                        });
                    }
                    self.structs.insert(name, StructInfo { generics, fields });
                }
                Decl::Enum(item) => {
                    let name = item.name.name.clone();
                    if self.type_kinds.get(&name) != Some(&TypeKind::Enum)
                        || self.enums.contains_key(&name)
                    {
                        continue;
                    }
                    let generics = self.decl_generics.get(&name).cloned().unwrap_or_default();
                    let mut variants = Vec::new();
                    for variant in &item.variants {
                        let mut payload = Vec::new();
                        for ty in &variant.payload {
                            let resolved = self.resolve_type(ty, &generics, None);
                            if resolved.contains_ref() {
                                self.error(
                                    "E5003",
                                    "reference types are only allowed as function parameters",
                                    ty.span,
                                );
                            }
                            payload.push(resolved);
                        }
                        variants.push(VariantInfo {
                            name: variant.name.name.clone(),
                            payload,
                        });
                    }
                    self.enums.insert(name, EnumInfo { generics, variants });
                }
                Decl::Trait(item) => {
                    let name = item.name.name.clone();
                    if self.type_kinds.get(&name) != Some(&TypeKind::Trait)
                        || self.traits.contains_key(&name)
                    {
                        continue;
                    }
                    let generics = self.decl_generics.get(&name).cloned().unwrap_or_default();
                    let mut scope = generics.clone();
                    scope.push("Self".to_string());
                    let self_ty = Ty::Generic("Self".to_string());
                    let mut methods = Vec::new();
                    let mut defaults = Vec::new();
                    for method in &item.methods {
                        let info = self.build_sig_info(&method.sig, &scope, Some(&self_ty));
                        methods.push(MethodDef {
                            name: method.sig.name.name.clone(),
                            info,
                            self_ty: self_ty.clone(),
                            visibility: Visibility::Public,
                            trait_impl: true,
                        });
                        if let Some(body) = &method.default {
                            defaults.push((method.sig.name.name.clone(), body.clone()));
                        }
                    }
                    let bounds = bounds_of(&item.generics, None);
                    self.traits.insert(
                        name,
                        TraitInfo {
                            generics,
                            bounds,
                            methods,
                            defaults,
                        },
                    );
                }
                _ => {}
            }
        }

        for decl in &program.decls {
            match decl {
                Decl::Fn(item) => {
                    let name = item.name.name.clone();
                    if self.functions.contains_key(&name) || is_prelude_fn(&name) {
                        self.error(
                            "E3003",
                            format!("duplicate function definition `{name}`"),
                            item.name.span,
                        );
                        continue;
                    }
                    let info = self.build_fn_info(item, None);
                    if item.is_extern {
                        self.check_extern_signature(item, &info);
                    }
                    self.functions.insert(name, info);
                }
                Decl::Const(item) => {
                    let name = item.name.name.clone();
                    if self.consts.contains_key(&name) {
                        self.error(
                            "E3003",
                            format!("duplicate constant definition `{name}`"),
                            item.name.span,
                        );
                        continue;
                    }
                    let ty = self.resolve_type(&item.ty, &[], None);
                    if ty.contains_ref() {
                        self.error(
                            "E5003",
                            "reference types are only allowed as function parameters",
                            item.ty.span,
                        );
                    }
                    self.consts.insert(name, ty);
                }
                Decl::Impl(item) => {
                    if let Some(name) = type_path_name(&item.self_ty) {
                        self.current_module = module_owner(&name);
                    }
                    let impl_generics = generics_of(&item.generics);
                    let trait_name = item.trait_ty.as_ref().and_then(type_path_name);
                    let trait_args = item
                        .trait_ty
                        .as_ref()
                        .map(type_path_args)
                        .unwrap_or_default();
                    let self_ty = self.resolve_type(&item.self_ty, &impl_generics, None);
                    let self_name = self.type_name_of(&self_ty);
                    let impl_bounds = bounds_of(&item.generics, None);
                    let mut methods = Vec::new();
                    let trait_impl = trait_name.is_some();
                    for method in &item.methods {
                        let info = self.build_fn_info_scoped(
                            method,
                            &impl_generics,
                            &impl_bounds,
                            Some(&self_ty),
                        );
                        methods.push(MethodDef {
                            name: method.name.name.clone(),
                            info,
                            self_ty: self_ty.clone(),
                            visibility: method.visibility,
                            trait_impl,
                        });
                    }
                    self.impls.push(ImplInfo {
                        self_name,
                        self_ty,
                        generics: impl_generics,
                        trait_name,
                        trait_args,
                        methods,
                    });
                }
                _ => {}
            }
        }

        self.synthesize_trait_defaults();
    }

    /// Instantiate omitted trait default methods (v0.5 M23C 35th slice).
    ///
    /// Each concrete impl gets ordinary `MethodDef` entries for trait methods
    /// it did not provide, with `Self` and the trait type arguments substituted
    /// by the impl header. Provided methods keep higher priority because they
    /// are registered first and the omission check skips them.
    fn synthesize_trait_defaults(&mut self) {
        let impls: Vec<ImplInfo> = self.impls.clone();
        for (index, info) in impls.iter().enumerate() {
            let Some(trait_name) = info.trait_name.clone() else {
                continue;
            };
            let Some(trait_info) = self.traits.get(&trait_name).cloned() else {
                continue;
            };
            if trait_info.defaults.is_empty() {
                continue;
            }
            if trait_info.generics.len() != info.trait_args.len() {
                continue;
            }
            let mut subst: HashMap<String, Ty> = HashMap::new();
            for (name, arg) in trait_info.generics.iter().zip(info.trait_args.iter()) {
                let ty = self.resolve_type(arg, &info.generics, Some(&info.self_ty));
                subst.insert(name.clone(), ty);
            }
            subst.insert("Self".to_string(), info.self_ty.clone());
            for (name, _) in &trait_info.defaults {
                if info.methods.iter().any(|method| method.name == *name) {
                    continue;
                }
                let Some(def) = trait_info.methods.iter().find(|method| method.name == *name)
                else {
                    continue;
                };
                let mut fn_info = def.info.clone();
                fn_info.generics = info.generics.clone();
                for param in &mut fn_info.params {
                    param.ty = subst_named(&param.ty, &subst);
                }
                fn_info.ret = subst_named(&fn_info.ret, &subst);
                self.impls[index].methods.push(MethodDef {
                    name: name.clone(),
                    info: fn_info,
                    self_ty: info.self_ty.clone(),
                    visibility: Visibility::Public,
                    trait_impl: true,
                });
            }
        }
    }

    fn register_type(&mut self, name: &Ident, generics: Vec<String>, kind: TypeKind) {
        let key = name.name.clone();
        if self.type_kinds.contains_key(&key)
            || self.structs.contains_key(&key)
            || self.enums.contains_key(&key)
            || self.traits.contains_key(&key)
            || is_reserved_type(&key)
        {
            self.error(
                "E3003",
                format!("duplicate type definition `{key}`"),
                name.span,
            );
            return;
        }
        self.type_kinds.insert(key.clone(), kind);
        self.decl_generics.insert(key, generics);
    }

    fn register_alias(&mut self, name: &Ident) -> bool {
        let key = name.name.clone();
        if self.type_kinds.contains_key(&key)
            || self.alias_asts.contains_key(&key)
            || is_reserved_type(&key)
        {
            self.error(
                "E3003",
                format!("duplicate type definition `{key}`"),
                name.span,
            );
            return false;
        }
        true
    }

    fn type_name_of(&self, ty: &Ty) -> String {
        match ty {
            Ty::Struct(name, _) | Ty::Enum(name, _) => name.clone(),
            _ => String::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Type expression resolution
    // -----------------------------------------------------------------------

    fn resolve_type(&mut self, ty: &TypeExpr, scope: &[String], self_ty: Option<&Ty>) -> Ty {
        self.resolve_type_depth(ty, scope, self_ty, 0)
    }

    fn resolve_type_depth(
        &mut self,
        ty: &TypeExpr,
        scope: &[String],
        self_ty: Option<&Ty>,
        depth: usize,
    ) -> Ty {
        if depth > 32 {
            self.error("E3004", "cyclic type alias", ty.span);
            return Ty::Error;
        }
        match &ty.kind {
            TypeExprKind::Unit => Ty::Unit,
            TypeExprKind::Error => Ty::Error,
            TypeExprKind::Option(inner) => {
                let inner = self.resolve_type_depth(inner, scope, self_ty, depth);
                Ty::Option(Box::new(inner))
            }
            TypeExprKind::Array { elem, len } => {
                let elem = self.resolve_type_depth(elem, scope, self_ty, depth);
                match len {
                    Some(len) => {
                        let n = self.eval_array_len(len);
                        Ty::ArrayN(Box::new(elem), n)
                    }
                    None => Ty::Array(Box::new(elem)),
                }
            }
            TypeExprKind::Ref { mutable, ty: inner } => {
                let inner = self.resolve_type_depth(inner, scope, self_ty, depth);
                Ty::Ref {
                    mutable: *mutable,
                    inner: Box::new(inner),
                }
            }
            TypeExprKind::Fn { params, ret } => {
                let mut resolved = Vec::new();
                for param in params {
                    resolved.push(self.resolve_type_depth(param, scope, self_ty, depth));
                }
                let ret = self.resolve_type_depth(ret, scope, self_ty, depth);
                Ty::Fn(resolved, Box::new(ret))
            }
            TypeExprKind::Path { path, args } => {
                let name = path
                    .last()
                    .map(|ident| ident.name.clone())
                    .unwrap_or_default();
                if name == "Self" {
                    if !args.is_empty() {
                        self.error("E4002", "`Self` does not take type arguments", ty.span);
                    }
                    return self_ty.cloned().unwrap_or(Ty::Generic("Self".to_string()));
                }
                if scope.iter().any(|g| g == &name) {
                    if !args.is_empty() {
                        self.error(
                            "E4002",
                            format!("type parameter `{name}` does not take arguments"),
                            ty.span,
                        );
                    }
                    return Ty::Generic(name);
                }
                let mut resolved_args = Vec::new();
                for arg in args {
                    resolved_args.push(self.resolve_type_depth(arg, scope, self_ty, depth));
                }
                if let Some(builtin) = self.builtin_type(&name, &resolved_args, ty.span) {
                    return builtin;
                }
                if let Some(alias) = self.alias_asts.get(&name).cloned() {
                    if !resolved_args.is_empty() {
                        self.error("E4002", "type aliases do not take type arguments", ty.span);
                    }
                    return self.resolve_type_depth(&alias, scope, self_ty, depth + 1);
                }
                match self.type_kinds.get(&name) {
                    Some(TypeKind::Struct) => Ty::Struct(name, resolved_args),
                    Some(TypeKind::Enum) => Ty::Enum(name, resolved_args),
                    Some(TypeKind::Trait) => {
                        self.error(
                            "E3004",
                            format!("trait `{name}` cannot be used as a type"),
                            ty.span,
                        );
                        Ty::Error
                    }
                    None => {
                        self.error("E3004", format!("unknown type `{name}`"), ty.span);
                        Ty::Error
                    }
                }
            }
        }
    }

    fn builtin_type(&mut self, name: &str, args: &[Ty], span: Span) -> Option<Ty> {
        macro_rules! no_args {
            ($ty:expr) => {{
                if !args.is_empty() {
                    self.error(
                        "E4002",
                        format!("`{name}` does not take type arguments"),
                        span,
                    );
                    return Some(Ty::Error);
                }
                Some($ty)
            }};
        }
        match name {
            "Unit" => no_args!(Ty::Unit),
            "Bool" => no_args!(Ty::Bool),
            "Char" => no_args!(Ty::Char),
            "String" => no_args!(Ty::String),
            "Int" | "Int64" => no_args!(Ty::Int(IntTy::I64)),
            "Int8" => no_args!(Ty::Int(IntTy::I8)),
            "Int16" => no_args!(Ty::Int(IntTy::I16)),
            "Int32" => no_args!(Ty::Int(IntTy::I32)),
            "UInt8" => no_args!(Ty::Int(IntTy::U8)),
            "UInt16" => no_args!(Ty::Int(IntTy::U16)),
            "UInt32" => no_args!(Ty::Int(IntTy::U32)),
            "UInt64" => no_args!(Ty::Int(IntTy::U64)),
            "Float" | "Float64" => no_args!(Ty::Float(FloatTy::F64)),
            "Float32" => no_args!(Ty::Float(FloatTy::F32)),
            "Option" => {
                if args.len() != 1 {
                    self.error("E4002", "`Option` expects exactly 1 type argument", span);
                    return Some(Ty::Error);
                }
                Some(Ty::Option(Box::new(args[0].clone())))
            }
            "Result" => {
                if args.len() != 2 {
                    self.error("E4002", "`Result` expects exactly 2 type arguments", span);
                    return Some(Ty::Error);
                }
                Some(Ty::Result(
                    Box::new(args[0].clone()),
                    Box::new(args[1].clone()),
                ))
            }
            // `Map<K, V>` is an opaque built-in heap value (v0.5 M23C
            // twenty-ninth slice). It is modelled as an undeclared `Ty::Struct`
            // like `Error`/`Output`/`Module`, so MIR lowering represents it as
            // a pointer without adding a dedicated type variant.
            "Map" => {
                if args.len() != 2 {
                    self.error("E4002", "`Map` expects exactly 2 type arguments", span);
                    return Some(Ty::Error);
                }
                Some(Ty::Struct(
                    "Map".to_string(),
                    vec![args[0].clone(), args[1].clone()],
                ))
            }
            // `Json` is the opaque `std::json` document value (v0.5 M23C
            // thirty-second slice); it takes no type arguments and is
            // modelled as an undeclared struct like `Map`.
            "Json" => no_args!(Ty::Struct("Json".to_string(), vec![])),
            _ => None,
        }
    }

    fn eval_array_len(&mut self, expr: &Expr) -> usize {
        if let ExprKind::Int(text) = &expr.kind {
            if let Some(value) = parse_int_literal(text) {
                return value as usize;
            }
        }
        self.error(
            "E4002",
            "array length must be an integer literal",
            expr.span,
        );
        0
    }

    // -----------------------------------------------------------------------
    // Signature construction
    // -----------------------------------------------------------------------

    /// Validate an `extern fn` system-library declaration (v0.6.1): no
    /// generics or `where` clause, and only the scalar FFI subset `Int` /
    /// `Float64` (plus `Unit` as the return type).
    fn check_extern_signature(&mut self, decl: &FnDecl, info: &FnInfo) {
        let name = &decl.name.name;
        if let Some(library) = &decl.extern_library {
            if !is_valid_extern_library(library) {
                self.error(
                    "E9009",
                    format!(
                        "invalid extern library name `{library}`: must be non-empty, not `.`/`..`, and must not contain `/`, `\\`, `:`, or whitespace"
                    ),
                    decl.name.span,
                );
            }
        }
        if decl.generics.is_some() || decl.where_clause.is_some() {
            self.error(
                "E9002",
                format!("extern function `{name}` must not be generic"),
                decl.name.span,
            );
        }
        for (param, decl_param) in info.params.iter().zip(decl.params.iter()) {
            if !is_extern_ffi_type(&param.ty) {
                let span = decl_param.ty.as_ref().map(|ty| ty.span).unwrap_or(decl_param.span);
                self.error(
                    "E9002",
                    format!(
                        "FFI-unsafe type `{}` in extern function `{name}` parameter `{}`",
                        param.ty, param.name
                    ),
                    span,
                );
            }
        }
        if !matches!(info.ret, Ty::Unit) && !is_extern_ffi_type(&info.ret) {
            self.error(
                "E9002",
                format!(
                    "FFI-unsafe return type `{}` in extern function `{name}`",
                    info.ret
                ),
                decl.ret.span,
            );
        }
    }

    fn check_extern_call(&mut self, info: &FnInfo, name: &str, span: Span) {
        if info.is_extern && self.unsafe_depth == 0 {
            self.error(
                "E4008",
                format!("extern function `{name}` is only allowed inside an `unsafe` block"),
                span,
            );
        }
    }

    fn build_fn_info(&mut self, decl: &FnDecl, self_ty: Option<&Ty>) -> FnInfo {
        let generics = generics_of(&decl.generics);
        let bounds = bounds_of(&decl.generics, decl.where_clause.as_ref());
        let mut params = Vec::new();
        for param in &decl.params {
            let ty = match &param.ty {
                Some(ty) => self.resolve_type(ty, &generics, self_ty),
                None => self_ty.cloned().unwrap_or(Ty::Unit),
            };
            params.push(ParamInfo {
                name: param.name.name.clone(),
                ty,
            });
        }
        let ret = self.resolve_type(&decl.ret, &generics, self_ty);
        if ret.contains_ref() {
            self.error(
                "E5003",
                "reference types are only allowed as function parameters",
                decl.ret.span,
            );
        }
        FnInfo {
            generics,
            bounds,
            params,
            ret,
            span: decl.span,
            visibility: decl.visibility,
            is_extern: decl.is_extern,
        }
    }

    /// Resolve a method signature under an enclosing `impl` generic scope
    /// (v0.5 M23C 34th slice). The returned `FnInfo.generics` lists impl
    /// parameters first, then method parameters, matching the lowering-side
    /// substitution order.
    fn build_fn_info_scoped(
        &mut self,
        decl: &FnDecl,
        impl_generics: &[String],
        impl_bounds: &HashMap<String, Vec<String>>,
        self_ty: Option<&Ty>,
    ) -> FnInfo {
        let mut generics = impl_generics.to_vec();
        generics.extend(generics_of(&decl.generics));
        let mut bounds = impl_bounds.clone();
        for (name, list) in bounds_of(&decl.generics, decl.where_clause.as_ref()) {
            bounds.entry(name).or_default().extend(list);
        }
        let mut params = Vec::new();
        for param in &decl.params {
            let ty = match &param.ty {
                Some(ty) => self.resolve_type(ty, &generics, self_ty),
                None => self_ty.cloned().unwrap_or(Ty::Unit),
            };
            params.push(ParamInfo {
                name: param.name.name.clone(),
                ty,
            });
        }
        let ret = self.resolve_type(&decl.ret, &generics, self_ty);
        if ret.contains_ref() {
            self.error(
                "E5003",
                "reference types are only allowed as function parameters",
                decl.ret.span,
            );
        }
        FnInfo {
            generics,
            bounds,
            params,
            ret,
            span: decl.span,
            visibility: decl.visibility,
            is_extern: decl.is_extern,
        }
    }

    fn build_sig_info(&mut self, sig: &FnSig, scope: &[String], self_ty: Option<&Ty>) -> FnInfo {
        let mut params = Vec::new();
        for param in &sig.params {
            let ty = match &param.ty {
                Some(ty) => self.resolve_type(ty, scope, self_ty),
                None => self_ty.cloned().unwrap_or(Ty::Unit),
            };
            params.push(ParamInfo {
                name: param.name.name.clone(),
                ty,
            });
        }
        let ret = self.resolve_type(&sig.ret, scope, self_ty);
        if ret.contains_ref() {
            self.error(
                "E5003",
                "reference types are only allowed as function parameters",
                sig.ret.span,
            );
        }
        FnInfo {
            generics: vec![],
            bounds: HashMap::new(),
            params,
            ret,
            span: sig.span,
            visibility: Visibility::Public,
            is_extern: false,
        }
    }

    // -----------------------------------------------------------------------
    // Body checking driver
    // -----------------------------------------------------------------------

    fn check_items(&mut self, program: &Program) {
        for decl in &program.decls {
            match decl {
                Decl::Const(item) => {
                    self.current_module = module_owner(&item.name.name);
                    let start = self.infer.len();
                    let declared = self
                        .consts
                        .get(&item.name.name)
                        .cloned()
                        .unwrap_or(Ty::Error);
                    self.ctx = Some(FnCtx {
                        return_ty: declared.clone(),
                        self_ty: None,
                        generics: vec![],
                        bounds: HashMap::new(),
                        scopes: vec![HashMap::new()],
                        loop_depth: 0,
                        borrows: vec![],
                    });
                    let value_ty = self.infer_expr(&item.value);
                    self.expect(&declared, &value_ty, item.value.span);
                    self.ctx = None;
                    self.finalize(start);
                }
                Decl::Fn(item) => {
                    self.current_module = module_owner(&item.name.name);
                    if item.is_extern || self.externs.contains(&item.name.name) {
                        continue;
                    }
                    if let Some(info) = self.functions.get(&item.name.name).cloned() {
                        self.check_fn(&info, &item.body, None);
                    }
                }
                Decl::Impl(item) => {
                    if let Some(name) = type_path_name(&item.self_ty) {
                        self.current_module = module_owner(&name);
                    }
                    let impl_generics = generics_of(&item.generics);
                    let trait_name = item.trait_ty.as_ref().and_then(type_path_name);
                    let self_ty = self.resolve_type(&item.self_ty, &impl_generics, None);
                    let self_name = self.type_name_of(&self_ty);
                    let impl_info = self
                        .impls
                        .iter()
                        .find(|info| {
                            info.self_name == self_name
                                && info.self_ty == self_ty
                                && info.trait_name == trait_name
                                && item.methods.iter().all(|method| {
                                    info.methods.iter().any(|def| def.name == method.name.name)
                                })
                        })
                        .cloned();
                    let Some(impl_info) = impl_info else {
                        continue;
                    };
                    for method in &item.methods {
                        let Some(def) = impl_info
                            .methods
                            .iter()
                            .find(|m| m.name == method.name.name)
                            .cloned()
                        else {
                            continue;
                        };
                        self.check_fn(&def.info, &method.body, Some(def.self_ty.clone()));
                    }
                }
                // Trait default bodies are checked exactly once in trait
                // context (`Self` is a rigid type bounded by this trait), so
                // the span-keyed type table is not overwritten per impl
                // (v0.5 M23C 35th slice). Lowering substitutes `Self` and the
                // trait arguments per concrete impl.
                Decl::Trait(item) => {
                    let name = item.name.name.clone();
                    let Some(trait_info) = self.traits.get(&name).cloned() else {
                        continue;
                    };
                    for method in &item.methods {
                        let Some(body) = &method.default else {
                            continue;
                        };
                        let Some(def) = trait_info
                            .methods
                            .iter()
                            .find(|def| def.name == method.sig.name.name)
                        else {
                            continue;
                        };
                        let mut info = def.info.clone();
                        info.generics = trait_info.generics.clone();
                        for (generic, list) in &trait_info.bounds {
                            info.bounds
                                .entry(generic.clone())
                                .or_default()
                                .extend(list.iter().cloned());
                        }
                        info.bounds
                            .entry("Self".to_string())
                            .or_default()
                            .push(name.clone());
                        self.check_fn(
                            &info,
                            body,
                            Some(Ty::Generic("Self".to_string())),
                        );
                    }
                }
                Decl::Test(item) => {
                    self.current_module = String::new();
                    let info = FnInfo {
                        generics: vec![],
                        bounds: HashMap::new(),
                        params: vec![],
                        ret: Ty::Unit,
                        span: item.span,
                        visibility: Visibility::Public,
                        is_extern: false,
                    };
                    self.check_fn(&info, &item.body, None);
                }
                Decl::Struct(item) => {
                    self.current_module = module_owner(&item.name.name);
                    let generics = generics_of(&item.generics);
                    if let Some(info) = self.structs.get(&item.name.name).cloned() {
                        for field in &item.fields {
                            let Some(default) = &field.default else {
                                continue;
                            };
                            let Some(field_info) =
                                info.fields.iter().find(|f| f.name == field.name.name)
                            else {
                                continue;
                            };
                            let start = self.infer.len();
                            self.ctx = Some(FnCtx {
                                return_ty: Ty::Unit,
                                self_ty: None,
                                generics: generics.clone(),
                                bounds: HashMap::new(),
                                scopes: vec![HashMap::new()],
                                loop_depth: 0,
                                borrows: vec![],
                            });
                            let value_ty = self.infer_expr(default);
                            self.expect(&field_info.ty, &value_ty, default.span);
                            self.ctx = None;
                            self.finalize(start);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn check_fn(&mut self, info: &FnInfo, body: &Block, self_ty: Option<Ty>) {
        let start = self.infer.len();
        let mut scope: HashMap<String, Var> = HashMap::new();
        for param in &info.params {
            let mutable = matches!(&param.ty, Ty::Ref { mutable: true, .. });
            if scope
                .insert(
                    param.name.clone(),
                    Var {
                        ty: param.ty.clone(),
                        mutable,
                    },
                )
                .is_some()
            {
                self.error(
                    "E3003",
                    format!("duplicate parameter `{}`", param.name),
                    info.span,
                );
            }
        }
        self.ctx = Some(FnCtx {
            return_ty: info.ret.clone(),
            self_ty: self_ty.clone(),
            generics: info.generics.clone(),
            bounds: info.bounds.clone(),
            scopes: vec![scope],
            loop_depth: 0,
            borrows: vec![],
        });
        self.check_block(body, true);
        self.ctx = None;
        self.finalize(start);
    }

    fn finalize(&mut self, start: usize) {
        let len = self.infer.len();
        for index in start..len {
            if self.infer.subst[index].is_some() {
                continue;
            }
            match self.infer.kinds[index] {
                VarKind::IntLit => {
                    self.infer.subst[index] = Some(Ty::int_default());
                }
                VarKind::FloatLit => {
                    self.infer.subst[index] = Some(Ty::float_default());
                }
                VarKind::Plain => {
                    if self.infer.must[index] {
                        let span = self.infer.spans[index];
                        self.error(
                            "E4003",
                            "cannot infer a unique type; add a type annotation",
                            span,
                        );
                    }
                    self.infer.subst[index] = Some(Ty::Error);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Scope helpers
    // -----------------------------------------------------------------------

    fn push_scope(&mut self) {
        if let Some(ctx) = &mut self.ctx {
            ctx.scopes.push(HashMap::new());
        }
    }

    fn pop_scope(&mut self) {
        if let Some(ctx) = &mut self.ctx {
            ctx.scopes.pop();
            let depth = ctx.scopes.len();
            ctx.borrows.retain(|borrow| borrow.depth <= depth);
        }
    }

    fn lookup_var(&self, name: &str) -> Option<Var> {
        self.ctx
            .as_ref()?
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    fn bind_var(&mut self, name: &Ident, var: Var) {
        let duplicate = self
            .ctx
            .as_ref()
            .and_then(|ctx| ctx.scopes.last())
            .map(|scope| scope.contains_key(&name.name))
            .unwrap_or(false);
        if duplicate {
            self.error(
                "E3003",
                format!("duplicate binding `{}`", name.name),
                name.span,
            );
        }
        if let Some(ctx) = &mut self.ctx {
            if let Some(scope) = ctx.scopes.last_mut() {
                scope.insert(name.name.clone(), var);
            }
        }
    }

    fn current_generics(&self) -> Vec<String> {
        self.ctx
            .as_ref()
            .map(|ctx| ctx.generics.clone())
            .unwrap_or_default()
    }

    fn current_self_ty(&self) -> Option<Ty> {
        self.ctx.as_ref().and_then(|ctx| ctx.self_ty.clone())
    }

    fn current_bounds(&self, generic: &str) -> Vec<String> {
        self.ctx
            .as_ref()
            .and_then(|ctx| ctx.bounds.get(generic).cloned())
            .unwrap_or_default()
    }

    // -----------------------------------------------------------------------
    // Statement checking
    // -----------------------------------------------------------------------

    fn check_block(&mut self, block: &Block, new_scope: bool) {
        if new_scope {
            self.push_scope();
        }
        for stmt in &block.stmts {
            self.check_stmt(stmt);
        }
        if new_scope {
            self.pop_scope();
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let(let_stmt) => {
                let generics = self.current_generics();
                let self_ty = self.current_self_ty();
                let annotation = match &let_stmt.ty {
                    Some(ty) => {
                        let resolved = self.resolve_type(ty, &generics, self_ty.as_ref());
                        if resolved.contains_ref() {
                            self.error(
                                "E5003",
                                "reference types are only allowed as function parameters",
                                ty.span,
                            );
                        }
                        Some(resolved)
                    }
                    None => None,
                };
                let value_ty = self.infer_expr(&let_stmt.value);
                let ty = match annotation {
                    Some(annotation) => {
                        self.expect(&annotation, &value_ty, let_stmt.value.span);
                        annotation
                    }
                    None => {
                        let resolved = self.resolve(&value_ty);
                        if ty_contains_ref_value(&resolved) {
                            self.error(
                                "E5003",
                                "reference types are only allowed as function parameters",
                                let_stmt.value.span,
                            );
                            let borrowed = match &let_stmt.value.kind {
                                ExprKind::Unary {
                                    op: UnaryOp::Ref { mutable },
                                    operand,
                                } => Some((operand.as_ref(), *mutable)),
                                _ => None,
                            };
                            if let Some((operand, mutable)) = borrowed {
                                self.record_active_borrow(operand, mutable);
                            }
                        }
                        value_ty
                    }
                };
                self.bind_var(
                    &let_stmt.name,
                    Var {
                        ty,
                        mutable: let_stmt.mutable,
                    },
                );
            }
            Stmt::Expr(expr_stmt) => {
                self.infer_expr(&expr_stmt.expr);
            }
            Stmt::Assign(assign) => {
                if !self.place_mutable(&assign.target) {
                    self.error(
                        "E5002",
                        "cannot assign to an immutable place",
                        assign.target.span,
                    );
                }
                let target_ty = self.infer_expr(&assign.target);
                let value_ty = self.infer_expr(&assign.value);
                self.expect(&target_ty, &value_ty, assign.value.span);
                if !matches!(assign.op, AssignOp::Assign) {
                    let resolved = self.resolve(&target_ty);
                    if !(resolved.is_numeric()
                        || matches!(resolved, Ty::Var(_) | Ty::Generic(_) | Ty::Error))
                    {
                        self.error(
                            "E4008",
                            format!(
                                "compound assignment requires a numeric type, found `{resolved}`"
                            ),
                            assign.target.span,
                        );
                    }
                }
            }
            Stmt::If(if_stmt) => self.check_if(if_stmt),
            Stmt::While(while_stmt) => {
                let cond_ty = self.infer_expr(&while_stmt.cond);
                self.expect(&Ty::Bool, &cond_ty, while_stmt.cond.span);
                self.enter_loop();
                self.check_block(&while_stmt.body, true);
                self.exit_loop();
            }
            Stmt::For(for_stmt) => self.check_for(for_stmt),
            Stmt::Match(match_stmt) => self.check_match(match_stmt),
            Stmt::Return(return_stmt) => {
                let expected = self
                    .ctx
                    .as_ref()
                    .map(|ctx| ctx.return_ty.clone())
                    .unwrap_or(Ty::Unit);
                match &return_stmt.value {
                    Some(value) => {
                        let ty = self.infer_expr(value);
                        self.expect(&expected, &ty, value.span);
                    }
                    None => {
                        self.expect(&expected, &Ty::Unit, return_stmt.span);
                    }
                }
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                let in_loop = self
                    .ctx
                    .as_ref()
                    .map(|ctx| ctx.loop_depth > 0)
                    .unwrap_or(false);
                if !in_loop {
                    self.error("E3006", "`break`/`continue` used outside a loop", *span);
                }
            }
            Stmt::Block(block) => self.check_block(block, true),
        }
    }

    fn enter_loop(&mut self) {
        if let Some(ctx) = &mut self.ctx {
            ctx.loop_depth += 1;
        }
    }

    fn exit_loop(&mut self) {
        if let Some(ctx) = &mut self.ctx {
            ctx.loop_depth = ctx.loop_depth.saturating_sub(1);
        }
    }

    fn check_if(&mut self, if_stmt: &IfStmt) {
        let cond_ty = self.infer_expr(&if_stmt.cond);
        self.expect(&Ty::Bool, &cond_ty, if_stmt.cond.span);
        self.check_block(&if_stmt.then_block, true);
        match &if_stmt.else_branch {
            Some(ElseBranch::ElseIf(inner)) => self.check_if(inner),
            Some(ElseBranch::Else(block)) => self.check_block(block, true),
            None => {}
        }
    }

    fn check_for(&mut self, for_stmt: &ForStmt) {
        let var_ty = match &for_stmt.range_end {
            Some(end) => {
                let start_ty = self.infer_expr(&for_stmt.iter);
                let end_ty = self.infer_expr(end);
                self.expect(&Ty::int_default(), &start_ty, for_stmt.iter.span);
                self.expect(&Ty::int_default(), &end_ty, end.span);
                Ty::int_default()
            }
            None => {
                let iter_ty = self.infer_expr(&for_stmt.iter);
                let resolved = self.auto_deref(&iter_ty);
                match resolved {
                    Ty::Array(elem) | Ty::ArrayN(elem, _) => *elem,
                    Ty::String => Ty::Char,
                    Ty::Var(_) | Ty::Error => Ty::Error,
                    other => {
                        self.error(
                            "E4001",
                            format!("`for` loop requires an array, found `{other}`"),
                            for_stmt.iter.span,
                        );
                        Ty::Error
                    }
                }
            }
        };
        self.push_scope();
        self.bind_var(
            &for_stmt.var,
            Var {
                ty: var_ty,
                mutable: false,
            },
        );
        self.enter_loop();
        self.check_block(&for_stmt.body, false);
        self.exit_loop();
        self.pop_scope();
    }

    fn check_match(&mut self, match_stmt: &MatchStmt) {
        let scrutinee = self.infer_expr(&match_stmt.scrutinee);
        for arm in &match_stmt.arms {
            self.push_scope();
            if let Some(pattern) = &arm.pattern {
                self.bind_pattern(pattern, &scrutinee);
            }
            self.check_block(&arm.body, false);
            self.pop_scope();
        }
        self.check_exhaustive(&scrutinee, &match_stmt.arms, match_stmt.span);
    }

    // -----------------------------------------------------------------------
    // Patterns and exhaustiveness
    // -----------------------------------------------------------------------

    fn bind_pattern(&mut self, pattern: &Pattern, scrutinee: &Ty) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Error => {}
            PatternKind::None => {
                let resolved = self.resolve(scrutinee);
                match resolved {
                    Ty::Option(_) | Ty::Var(_) | Ty::Error => {
                        if matches!(resolved, Ty::Var(_)) {
                            let fresh = self.fresh(VarKind::Plain, pattern.span, false);
                            self.expect(scrutinee, &Ty::Option(Box::new(fresh)), pattern.span);
                        }
                    }
                    other => self.error(
                        "E4001",
                        format!("`none` pattern requires an Option type, found `{other}`"),
                        pattern.span,
                    ),
                }
            }
            PatternKind::Literal(expr) => {
                let lit_ty = self.infer_expr(expr);
                self.expect(scrutinee, &lit_ty, expr.span);
            }
            PatternKind::Variant { name, args } => {
                match name.name.as_str() {
                    "some" => {
                        let fresh = self.fresh(VarKind::Plain, pattern.span, false);
                        self.expect(
                            scrutinee,
                            &Ty::Option(Box::new(fresh.clone())),
                            pattern.span,
                        );
                        self.bind_variant_args(args, &[fresh], pattern.span);
                    }
                    "ok" => {
                        let ok = self.fresh(VarKind::Plain, pattern.span, false);
                        let err = self.fresh(VarKind::Plain, pattern.span, false);
                        self.expect(
                            scrutinee,
                            &Ty::Result(Box::new(ok.clone()), Box::new(err)),
                            pattern.span,
                        );
                        self.bind_variant_args(args, &[ok], pattern.span);
                    }
                    "err" => {
                        let ok = self.fresh(VarKind::Plain, pattern.span, false);
                        let err = self.fresh(VarKind::Plain, pattern.span, false);
                        self.expect(
                            scrutinee,
                            &Ty::Result(Box::new(ok), Box::new(err.clone())),
                            pattern.span,
                        );
                        self.bind_variant_args(args, &[err], pattern.span);
                    }
                    _ => {
                        let resolved = self.resolve(scrutinee);
                        match resolved {
                            Ty::Enum(enum_name, targs) => {
                                let Some(info) = self.enums.get(&enum_name).cloned() else {
                                    return;
                                };
                                if let Some(variant) =
                                    info.variants.iter().find(|v| v.name == name.name)
                                {
                                    let payload = variant
                                        .payload
                                        .iter()
                                        .map(|ty| subst_generics(ty, &info.generics, &targs))
                                        .collect::<Vec<_>>();
                                    self.bind_variant_args(args, &payload, pattern.span);
                                } else if args.is_none() {
                                    // A bare identifier that is not a variant binds a value.
                                    self.bind_var(
                                        name,
                                        Var {
                                            ty: scrutinee.clone(),
                                            mutable: false,
                                        },
                                    );
                                } else {
                                    self.error(
                                        "E3001",
                                        format!(
                                            "enum `{enum_name}` has no variant `{}`",
                                            name.name
                                        ),
                                        name.span,
                                    );
                                }
                            }
                            Ty::Var(_) => {
                                if args.is_none() {
                                    self.bind_var(
                                        name,
                                        Var {
                                            ty: scrutinee.clone(),
                                            mutable: false,
                                        },
                                    );
                                } else {
                                    self.error(
                                        "E4006",
                                        format!(
                                            "cannot determine the enum type for pattern `{}`",
                                            name.name
                                        ),
                                        pattern.span,
                                    );
                                }
                            }
                            Ty::Error => {}
                            other => {
                                if args.is_none() {
                                    self.bind_var(
                                        name,
                                        Var {
                                            ty: scrutinee.clone(),
                                            mutable: false,
                                        },
                                    );
                                } else {
                                    self.error(
                                        "E4001",
                                        format!(
                                            "pattern `{}` does not match type `{other}`",
                                            name.name
                                        ),
                                        pattern.span,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn bind_variant_args(&mut self, args: &Option<Vec<Pattern>>, payload: &[Ty], span: Span) {
        let patterns = args.as_deref().unwrap_or(&[]);
        if patterns.len() != payload.len() {
            self.error(
                "E4002",
                format!(
                    "expected {} pattern argument(s), found {}",
                    payload.len(),
                    patterns.len()
                ),
                span,
            );
        }
        for (pattern, ty) in patterns.iter().zip(payload.iter()) {
            self.bind_pattern(pattern, ty);
        }
    }

    fn check_exhaustive(&mut self, scrutinee: &Ty, arms: &[MatchArm], span: Span) {
        let mut has_default = false;
        let mut wildcard = false;
        let mut covered: HashSet<String> = HashSet::new();
        for arm in arms {
            match &arm.pattern {
                None => has_default = true,
                Some(pattern) => match &pattern.kind {
                    PatternKind::Wildcard => wildcard = true,
                    PatternKind::None => {
                        covered.insert("none".to_string());
                    }
                    PatternKind::Variant { name, .. } => {
                        covered.insert(name.name.clone());
                    }
                    PatternKind::Literal(expr) => match &expr.kind {
                        ExprKind::Bool(true) => {
                            covered.insert("true".to_string());
                        }
                        ExprKind::Bool(false) => {
                            covered.insert("false".to_string());
                        }
                        _ => {}
                    },
                    PatternKind::Error => {}
                },
            }
        }
        if has_default || wildcard {
            return;
        }
        let resolved = self.resolve(scrutinee);
        // A bare identifier that is not an enum variant (or constructor) is a
        // binding pattern and therefore matches everything.
        for arm in arms {
            if let Some(pattern) = &arm.pattern {
                if let PatternKind::Variant { name, args: None } = &pattern.kind {
                    let is_constructor =
                        matches!(name.name.as_str(), "some" | "ok" | "err" | "none");
                    let is_variant = match &resolved {
                        Ty::Enum(enum_name, _) => self
                            .enums
                            .get(enum_name)
                            .map(|info| info.variants.iter().any(|v| v.name == name.name))
                            .unwrap_or(false),
                        _ => false,
                    };
                    if !is_constructor && !is_variant {
                        return;
                    }
                }
            }
        }
        match resolved {
            Ty::Enum(name, _) => {
                if let Some(info) = self.enums.get(&name).cloned() {
                    let missing = info
                        .variants
                        .iter()
                        .filter(|v| !covered.contains(&v.name))
                        .map(|v| v.name.clone())
                        .collect::<Vec<_>>();
                    if !missing.is_empty() {
                        self.error(
                            "E6001",
                            format!(
                                "non-exhaustive match: missing {}",
                                missing
                                    .iter()
                                    .map(|m| format!("`{m}`"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            span,
                        );
                    }
                }
            }
            Ty::Option(_) => {
                if !(covered.contains("none") && covered.contains("some")) {
                    self.error(
                        "E6001",
                        "non-exhaustive match: `none` and `some` must both be covered",
                        span,
                    );
                }
            }
            Ty::Result(_, _) => {
                if !(covered.contains("ok") && covered.contains("err")) {
                    self.error(
                        "E6001",
                        "non-exhaustive match: `ok` and `err` must both be covered",
                        span,
                    );
                }
            }
            Ty::Bool => {
                if !(covered.contains("true") && covered.contains("false")) {
                    self.error(
                        "E6001",
                        "non-exhaustive match: `true` and `false` must both be covered",
                        span,
                    );
                }
            }
            Ty::Var(_) | Ty::Error => {}
            _ => {
                self.error("E6001", "non-exhaustive match: add a `default` case", span);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Expression inference
    // -----------------------------------------------------------------------

    fn infer_expr(&mut self, expr: &Expr) -> Ty {
        let ty = self.infer_expr_inner(expr);
        self.recorded.push((expr.span, ty.clone()));
        ty
    }

    fn infer_expr_inner(&mut self, expr: &Expr) -> Ty {
        match &expr.kind {
            ExprKind::Int(text) => int_literal_ty(text, &mut self.infer, expr.span),
            ExprKind::Float(text) => {
                if text.ends_with("f32") {
                    Ty::Float(FloatTy::F32)
                } else if text.ends_with("f64") {
                    Ty::Float(FloatTy::F64)
                } else {
                    self.fresh(VarKind::FloatLit, expr.span, false)
                }
            }
            ExprKind::Str(_) => Ty::String,
            ExprKind::Char(_) => Ty::Char,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Unit => Ty::Unit,
            ExprKind::None => {
                let fresh = self.fresh(VarKind::Plain, expr.span, true);
                Ty::Option(Box::new(fresh))
            }
            ExprKind::SelfExpr => self.current_self_ty().unwrap_or_else(|| {
                self.error(
                    "E3001",
                    "`self` is only available inside a method",
                    expr.span,
                );
                Ty::Error
            }),
            ExprKind::Path(path) => self.infer_path_value(path),
            ExprKind::Call { callee, args } => self.infer_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.infer_method_call(receiver, method, args, expr.span),
            ExprKind::Field { receiver, field } => self.infer_field(receiver, field, expr.span),
            ExprKind::Index { target, index } => {
                let target_ty = self.infer_expr(target);
                let base = self.auto_deref(&target_ty);
                let elem = match base {
                    Ty::Array(elem) | Ty::ArrayN(elem, _) => *elem,
                    Ty::String => Ty::Char,
                    Ty::Error => Ty::Error,
                    other => {
                        self.error("E4001", format!("cannot index into `{other}`"), target.span);
                        Ty::Error
                    }
                };
                let index_ty = self.infer_expr(index);
                self.expect(&Ty::int_default(), &index_ty, index.span);
                elem
            }
            ExprKind::Unary { op, operand } => self.infer_unary(*op, operand, expr.span),
            ExprKind::Binary { left, op, right } => self.infer_binary(left, *op, right, expr.span),
            ExprKind::Cast {
                expr: inner, ty, ..
            } => {
                let generics = self.current_generics();
                let self_ty = self.current_self_ty();
                let target = self.resolve_type(ty, &generics, self_ty.as_ref());
                let source = self.infer_expr(inner);
                let resolved = self.resolve(&source);
                let ok = match &resolved {
                    Ty::Var(_) | Ty::Generic(_) | Ty::Error => true,
                    _ => {
                        (resolved.is_numeric() && target.is_numeric())
                            || (resolved == Ty::Char && target.is_integer())
                            || (resolved.is_integer() && target == Ty::Char)
                    }
                };
                if !ok {
                    self.error(
                        "E4001",
                        format!("cannot cast `{resolved}` to `{target}`"),
                        expr.span,
                    );
                }
                target
            }
            ExprKind::Try(inner) => self.infer_try(inner, expr.span),
            ExprKind::Array(elems) => {
                if elems.is_empty() {
                    let fresh = self.fresh(VarKind::Plain, expr.span, true);
                    Ty::Array(Box::new(fresh))
                } else {
                    let first = self.infer_expr(&elems[0]);
                    for elem in &elems[1..] {
                        let ty = self.infer_expr(elem);
                        self.expect(&first, &ty, elem.span);
                    }
                    Ty::Array(Box::new(first))
                }
            }
            ExprKind::ArrayRepeat { elem, len } => {
                let elem_ty = self.infer_expr(elem);
                let len_ty = self.infer_expr(len);
                self.expect(&Ty::int_default(), &len_ty, len.span);
                match &len.kind {
                    ExprKind::Int(text) => match parse_int_literal(text) {
                        Some(n) => Ty::ArrayN(Box::new(elem_ty), n as usize),
                        None => Ty::Array(Box::new(elem_ty)),
                    },
                    _ => Ty::Array(Box::new(elem_ty)),
                }
            }
            ExprKind::StructLiteral { ty, fields } => {
                self.infer_struct_literal(ty, fields, expr.span)
            }
            ExprKind::Lambda { params, ret, body } => {
                self.infer_lambda(params, ret, body, expr.span)
            }
            ExprKind::Paren(inner) => self.infer_expr(inner),
            ExprKind::UnsafeBlock(block) => {
                self.unsafe_depth += 1;
                self.check_block(block, true);
                self.unsafe_depth -= 1;
                Ty::Unit
            }
            ExprKind::Error => Ty::Error,
        }
    }

    fn infer_path_value(&mut self, path: &Path) -> Ty {
        let segments = &path.segments;
        if segments.is_empty() {
            return Ty::Error;
        }
        if segments.len() == 1 {
            let name = &segments[0].name;
            if is_unsafe_builtin(name) && self.unsafe_depth == 0 && self.lookup_var(name).is_none()
            {
                self.error(
                    "E4008",
                    format!("unsafe builtin `{name}` is only allowed inside an `unsafe` block"),
                    path.span,
                );
            }
            if let Some(var) = self.lookup_var(name) {
                return var.ty;
            }
            if let Some(ty) = self.consts.get(name) {
                return ty.clone();
            }
            if let Some(info) = self.functions.get(name).cloned() {
                self.check_extern_call(&info, name, path.span);
                return fn_ty(&info);
            }
            self.error("E3001", format!("undefined identifier `{name}`"), path.span);
            return Ty::Error;
        }

        let first = &segments[0].name;
        if let Some(module) = self.imports.get(first).cloned() {
            let key = segments[1..]
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join("::");
            if let Some(info) = self
                .modules
                .get(&module)
                .and_then(|members| members.get(&key))
                .cloned()
            {
                self.check_extern_call(&info, &key, path.span);
                return fn_ty(&info);
            }
            self.error(
                "E3001",
                format!("module `{first}` has no member `{key}`"),
                path.span,
            );
            return Ty::Error;
        }

        if self.current_generics().iter().any(|g| g == first) {
            self.error(
                "E3001",
                "associated function must be called directly",
                path.span,
            );
            return Ty::Error;
        }

        if segments.len() == 2 {
            if let Some(info) = self.enums.get(first) {
                let last = &segments[1].name;
                if let Some(variant) = info.variants.iter().find(|v| &v.name == last) {
                    if variant.payload.is_empty() {
                        return Ty::Enum(first.clone(), vec![]);
                    }
                }
            }
        }

        if let Some(info) = self.find_assoc_fn(first, segments.last().unwrap().name.as_str()) {
            self.check_assoc_visible(first, &info, path.span);
            return fn_ty(&info);
        }
        self.error(
            "E3001",
            format!("undefined identifier `{}`", path_text(path)),
            path.span,
        );
        Ty::Error
    }

    fn infer_call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Ty {
        self.check_call_borrows(args);
        if let ExprKind::Path(path) = &callee.kind {
            return self.infer_path_call(path, args, span);
        }
        let callee_ty = self.infer_expr(callee);
        self.call_value(callee_ty, args, span)
    }

    fn call_value(&mut self, callee_ty: Ty, args: &[Expr], span: Span) -> Ty {
        let resolved = self.resolve(&callee_ty);
        match resolved {
            Ty::Fn(params, ret) => {
                self.check_arg_count(params.len(), args.len(), span);
                for (param, arg) in params.iter().zip(args.iter()) {
                    let ty = self.infer_expr(arg);
                    self.expect(param, &ty, arg.span);
                }
                *ret
            }
            Ty::Var(id) => match self.infer.unresolved_kind(id) {
                Some(VarKind::Plain) => {
                    let param_tys = args
                        .iter()
                        .map(|arg| self.infer_expr(arg))
                        .collect::<Vec<_>>();
                    let ret = self.fresh(VarKind::Plain, span, true);
                    let fn_ty = Ty::Fn(param_tys, Box::new(ret.clone()));
                    self.expect(&callee_ty, &fn_ty, span);
                    ret
                }
                _ => {
                    self.error("E4009", "expression is not callable", span);
                    Ty::Error
                }
            },
            Ty::Error => Ty::Error,
            other => {
                self.error("E4009", format!("`{other}` is not callable"), span);
                Ty::Error
            }
        }
    }

    fn infer_path_call(&mut self, path: &Path, args: &[Expr], span: Span) -> Ty {
        let segments = &path.segments;
        if segments.len() == 1 {
            let name = segments[0].name.clone();
            match name.as_str() {
                "format" => {
                    if args.is_empty() {
                        self.error(
                            "E4002",
                            "`format` requires at least a template argument",
                            span,
                        );
                        return Ty::Error;
                    }
                    let template_ty = self.infer_expr(&args[0]);
                    self.expect(&Ty::String, &template_ty, args[0].span);
                    for arg in &args[1..] {
                        self.infer_expr(arg);
                    }
                    return Ty::String;
                }
                "dbg" => {
                    if args.len() != 1 {
                        self.error("E4002", "`dbg` expects exactly 1 argument", span);
                        return Ty::Error;
                    }
                    return self.infer_expr(&args[0]);
                }
                "some" => {
                    if args.len() != 1 {
                        self.error("E4002", "`some` expects exactly 1 argument", span);
                        return Ty::Error;
                    }
                    let inner = self.infer_expr(&args[0]);
                    return Ty::Option(Box::new(inner));
                }
                "ok" => {
                    if args.len() != 1 {
                        self.error("E4002", "`ok` expects exactly 1 argument", span);
                        return Ty::Error;
                    }
                    let ok = self.infer_expr(&args[0]);
                    let err = self.fresh(VarKind::Plain, span, true);
                    return Ty::Result(Box::new(ok), Box::new(err));
                }
                "err" => {
                    if args.len() != 1 {
                        self.error("E4002", "`err` expects exactly 1 argument", span);
                        return Ty::Error;
                    }
                    let err = self.infer_expr(&args[0]);
                    let ok = self.fresh(VarKind::Plain, span, true);
                    return Ty::Result(Box::new(ok), Box::new(err));
                }
                _ => {}
            }
            if is_unsafe_builtin(&name)
                && self.unsafe_depth == 0
                && self.lookup_var(&name).is_none()
            {
                self.error(
                    "E4008",
                    format!("unsafe builtin `{name}` is only allowed inside an `unsafe` block"),
                    span,
                );
            }
            if let Some(var) = self.lookup_var(&name) {
                return self.call_value(var.ty, args, span);
            }
            if let Some(info) = self.functions.get(&name).cloned() {
                self.check_extern_call(&info, &name, span);
                return self.call_fn(&info, args, span);
            }
            self.error("E3001", format!("undefined function `{name}`"), path.span);
            return Ty::Error;
        }

        let first = segments[0].name.clone();
        if let Some(module) = self.imports.get(&first).cloned() {
            let key = segments[1..]
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join("::");
            if let Some(info) = self
                .modules
                .get(&module)
                .and_then(|members| members.get(&key))
                .cloned()
            {
                self.check_extern_call(&info, &key, span);
                return self.call_fn(&info, args, span);
            }
            self.error(
                "E3001",
                format!("module `{first}` has no function `{key}`"),
                path.span,
            );
            return Ty::Error;
        }

        if self.current_generics().iter().any(|g| g == &first) {
            if self.current_bounds(&first).is_empty() {
                self.error(
                    "E3001",
                    format!("type parameter `{first}` has no associated functions"),
                    path.span,
                );
                return Ty::Error;
            }
            for arg in args {
                self.infer_expr(arg);
            }
            return Ty::Generic(first);
        }

        if let Some(info) = self.enums.get(&first).cloned() {
            if segments.len() == 2 {
                if let Some(variant) = info.variants.iter().find(|v| v.name == segments[1].name) {
                    return self.construct_variant(&first, &info, variant, args, span);
                }
            }
            self.error(
                "E3001",
                format!(
                    "enum `{first}` has no variant `{}`",
                    segments.last().unwrap().name
                ),
                path.span,
            );
            return Ty::Error;
        }

        if let Some(info) = self.find_assoc_fn(&first, segments.last().unwrap().name.as_str()) {
            self.check_assoc_visible(&first, &info, path.span);
            return self.call_fn(&info, args, span);
        }
        // `Map<K, V>::new()` is the static form of the built-in opaque map
        // (v0.5 M23C thirtieth slice). The key/value types are inferred from
        // the surrounding annotation or call context; an unconstrained use is
        // rejected like an unannotated `map::new()`.
        if first == "Map" && segments.len() == 2 && segments[1].name == "new" {
            self.check_arg_count(0, args.len(), span);
            let key = self.fresh(VarKind::Plain, span, true);
            let value = self.fresh(VarKind::Plain, span, true);
            return Ty::Struct("Map".to_string(), vec![key, value]);
        }
        self.error(
            "E3001",
            format!("undefined function `{}`", path_text(path)),
            path.span,
        );
        Ty::Error
    }

    fn construct_variant(
        &mut self,
        enum_name: &str,
        info: &EnumInfo,
        variant: &VariantInfo,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        let mut targs = Vec::new();
        for _ in &info.generics {
            targs.push(self.fresh(VarKind::Plain, span, false));
        }
        let payload = variant
            .payload
            .iter()
            .map(|ty| subst_generics(ty, &info.generics, &targs))
            .collect::<Vec<_>>();
        self.check_arg_count(payload.len(), args.len(), span);
        for (param, arg) in payload.iter().zip(args.iter()) {
            let ty = self.infer_expr(arg);
            self.expect(param, &ty, arg.span);
        }
        Ty::Enum(enum_name.to_string(), targs)
    }

    fn call_fn(&mut self, info: &FnInfo, args: &[Expr], span: Span) -> Ty {
        let (params, ret, map) = self.instantiate_fn(info);
        self.check_arg_count(params.len(), args.len(), span);
        for (param, arg) in params.iter().zip(args.iter()) {
            let ty = self.infer_expr(arg);
            self.expect(param, &ty, arg.span);
        }
        self.check_bounds(info, &map, span);
        ret
    }

    fn instantiate_fn(&mut self, info: &FnInfo) -> (Vec<Ty>, Ty, HashMap<String, Ty>) {
        let mut map = HashMap::new();
        for generic in &info.generics {
            map.insert(generic.clone(), self.fresh(VarKind::Plain, info.span, true));
        }
        let params = info
            .params
            .iter()
            .map(|param| subst_named(&param.ty, &map))
            .collect::<Vec<_>>();
        let ret = subst_named(&info.ret, &map);
        (params, ret, map)
    }

    fn find_assoc_fn(&self, type_name: &str, method: &str) -> Option<FnInfo> {
        // Prefer concrete impls (`impl Box<Int>`) over impl-level generic ones
        // when both expose the same associated function (v0.5 M23C 34th
        // slice); generic impl signatures carry their impl parameters in
        // `FnInfo.generics`, so `call_fn` instantiates them from the call.
        let mut generic: Option<FnInfo> = None;
        for info in &self.impls {
            if info.self_name != type_name {
                continue;
            }
            for def in &info.methods {
                let has_self = def
                    .info
                    .params
                    .first()
                    .map(|param| param.name == "self")
                    .unwrap_or(false);
                if def.name == method && !has_self {
                    if info.generics.is_empty() {
                        return Some(def.info.clone());
                    }
                    if generic.is_none() {
                        generic = Some(def.info.clone());
                    }
                }
            }
        }
        generic
    }

    fn check_assoc_visible(&mut self, type_name: &str, info: &FnInfo, span: Span) {
        if matches!(info.visibility, Visibility::Private)
            && module_owner(type_name) != self.current_module
        {
            self.error(
                "E3002",
                format!("associated function on `{type_name}` is private"),
                span,
            );
        }
    }

    /// Resolve a method on `type_name<actual_targs>`, binding impl-level type
    /// parameters from the receiver type (v0.5 M23C 34th slice). Concrete
    /// impls win over impl-level generic ones; two matching generic impls are
    /// reported as ambiguous.
    fn find_method_subst(
        &self,
        type_name: &str,
        actual_targs: &[Ty],
        method: &str,
    ) -> MethodLookup {
        let mut generic: Option<(MethodDef, HashMap<String, Ty>, usize)> = None;
        for info in &self.impls {
            if info.self_name != type_name {
                continue;
            }
            let Some(def) = info.methods.iter().find(|def| def.name == method).cloned() else {
                continue;
            };
            let mut subst: HashMap<String, Ty> = HashMap::new();
            if info.generics.is_empty() {
                let matches = matches!(
                    &info.self_ty,
                    Ty::Struct(_, args) | Ty::Enum(_, args)
                        if args.len() == actual_targs.len()
                            && args.iter().zip(actual_targs).all(|(a, b)| a == b)
                );
                if matches {
                    return MethodLookup::Found {
                        def,
                        subst,
                        impl_generic_count: 0,
                    };
                }
            } else if match_impl_pattern(
                &info.self_ty,
                type_name,
                actual_targs,
                &info.generics,
                &mut subst,
            ) {
                if generic.is_some() {
                    return MethodLookup::Ambiguous;
                }
                generic = Some((def, subst, info.generics.len()));
            }
        }
        match generic {
            Some((def, subst, impl_generic_count)) => MethodLookup::Found {
                def,
                subst,
                impl_generic_count,
            },
            None => MethodLookup::Missing,
        }
    }

    fn infer_method_call(
        &mut self,
        receiver: &Expr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        self.check_call_borrows(args);
        let recv_ty = self.infer_expr(receiver);
        let base = self.auto_deref(&recv_ty);
        match base {
            Ty::String => self.string_method(&method.name, args, method.span),
            Ty::Array(elem) => self.array_method(*elem, &method.name, args, method.span),
            Ty::ArrayN(elem, _) => self.array_method(*elem, &method.name, args, method.span),
            Ty::Option(inner) => self.option_method(*inner, &method.name, args, method.span),
            Ty::Result(ok, err) => self.result_method(*ok, *err, &method.name, args, method.span),
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char => {
                self.primitive_method(&base, &method.name, args, method.span)
            }
            Ty::Struct(name, targs) => {
                // `Map<K, V>` is an opaque built-in heap value; its methods are
                // checked directly against the key/value type arguments instead
                // of the user `impl` table (v0.5 M23C thirtieth slice).
                if name == "Map" && targs.len() == 2 {
                    // `len` does not constrain K/V, so a direct fresh
                    // `Map::new()`/`map::new()` receiver would stay uninferred
                    // and report E4003; default its still-unbound plain K/V
                    // to `Int` (v0.5 M23C 91st slice). Bound receivers keep
                    // their variables so later `insert`/`get` calls and
                    // annotations still constrain K/V.
                    if method.name == "len" && self.is_fresh_map_new_expr(receiver) {
                        self.default_map_len_receiver(&targs);
                    }
                    self.map_method(&targs[0], &targs[1], &method.name, args, method.span)
                } else {
                    self.method_on_named(&name, &recv_ty, receiver, method, args, span)
                }
            }
            Ty::Enum(name, _) => {
                self.method_on_named(&name, &recv_ty, receiver, method, args, span)
            }
            Ty::Generic(generic) => {
                self.method_on_generic(&generic, &recv_ty, receiver, method, args, span)
            }
            Ty::Var(_) => {
                self.error(
                    "E4006",
                    format!(
                        "cannot infer the receiver type for method `{}`; add an annotation",
                        method.name
                    ),
                    receiver.span,
                );
                Ty::Error
            }
            Ty::Error => Ty::Error,
            other => {
                self.error(
                    "E4006",
                    format!("type `{other}` has no method `{}`", method.name),
                    method.span,
                );
                Ty::Error
            }
        }
    }

    /// True when `expr` is a direct `Map::new()` or imported
    /// `<map>::new()` call (parentheses allowed) producing an unbound fresh
    /// temporary map (v0.5 M23C 91st slice). A path/field receiver names a
    /// binding whose variables may still be constrained by later calls.
    fn is_fresh_map_new_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call { callee, args } if args.is_empty() => {
                let ExprKind::Path(path) = &callee.kind else {
                    return false;
                };
                if path.segments.len() != 2 {
                    return false;
                }
                if path.segments[0].name == "Map" && path.segments[1].name == "new" {
                    return true;
                }
                self.imports
                    .get(&path.segments[0].name)
                    .is_some_and(|module| module == "std::map")
                    && path.segments[1].name == "new"
            }
            ExprKind::Paren(inner) => self.is_fresh_map_new_expr(inner),
            _ => false,
        }
    }

    /// Default still-unbound plain `Map<K, V>` type variables of a direct
    /// fresh `Map::new()`/`map::new()` receiver to `Int` for the
    /// K/V-independent `len` method (v0.5 M23C 91st slice). The call checks
    /// as `Map<Int, Int>` and lowers to a reclaimable temporary map, while
    /// bound receivers, annotated maps, argument-constrained calls
    /// (`insert`/`get`/`remove`) and other unconstrained uses keep their
    /// existing inference and E4003 diagnostics.
    fn default_map_len_receiver(&mut self, targs: &[Ty]) {
        for arg in targs {
            let Ty::Var(id) = self.resolve(arg) else {
                continue;
            };
            if matches!(self.infer.unresolved_kind(id), Some(VarKind::Plain)) {
                let _ = self.infer.unify(&Ty::Var(id), &Ty::int_default());
            }
        }
    }

    /// Type-check the built-in `Map<K, V>` methods (v0.5 M23C thirtieth
    /// slice). Keys/values follow the same subset rules as the module-qualified
    /// form; the MIR lowering performs the final supported-type check.
    fn map_method(&mut self, key: &Ty, value: &Ty, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "insert" => {
                self.check_arg_count(2, args.len(), span);
                if let Some(arg) = args.first() {
                    let ty = self.infer_expr(arg);
                    self.expect(key, &ty, arg.span);
                }
                if let Some(arg) = args.get(1) {
                    let ty = self.infer_expr(arg);
                    self.expect(value, &ty, arg.span);
                }
                Ty::Unit
            }
            "get" => {
                self.check_arg_count(1, args.len(), span);
                if let Some(arg) = args.first() {
                    let ty = self.infer_expr(arg);
                    self.expect(key, &ty, arg.span);
                }
                Ty::Option(Box::new(value.clone()))
            }
            "remove" => {
                self.check_arg_count(1, args.len(), span);
                if let Some(arg) = args.first() {
                    let ty = self.infer_expr(arg);
                    self.expect(key, &ty, arg.span);
                }
                Ty::Unit
            }
            "len" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Int(IntTy::I64)
            }
            "keys" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Array(Box::new(key.clone()))
            }
            other => {
                self.error(
                    "E4006",
                    format!("type `Map<K, V>` has no method `{other}`"),
                    span,
                );
                Ty::Error
            }
        }
    }

    fn method_on_named(
        &mut self,
        name: &str,
        recv_ty: &Ty,
        receiver: &Expr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        let base = self.auto_deref(recv_ty);
        let actual_targs: Vec<Ty> = match &base {
            Ty::Struct(_, args) | Ty::Enum(_, args) => {
                args.iter().map(|arg| self.resolve_default(arg)).collect()
            }
            _ => Vec::new(),
        };
        let (def, impl_subst, impl_generic_count) =
            match self.find_method_subst(name, &actual_targs, &method.name) {
                MethodLookup::Found {
                    def,
                    subst,
                    impl_generic_count,
                } => (def, subst, impl_generic_count),
                MethodLookup::Ambiguous => {
                    self.error(
                        "E4008",
                        format!("ambiguous generic impl for method `{}` on `{name}`", method.name),
                        method.span,
                    );
                    return Ty::Error;
                }
                MethodLookup::Missing => {
                    self.error(
                        "E4006",
                        format!("type `{name}` has no method `{}`", method.name),
                        method.span,
                    );
                    return Ty::Error;
                }
            };
        if !def.trait_impl
            && matches!(def.visibility, Visibility::Private)
            && module_owner(name) != self.current_module
        {
            self.error(
                "E3002",
                format!("method `{}` is private in `{name}`", method.name),
                method.span,
            );
        }
        // Bind impl-level type parameters from the receiver before
        // instantiating method-level parameters (v0.5 M23C 34th slice).
        let mut info = def.info.clone();
        for param in &mut info.params {
            param.ty = subst_named(&param.ty, &impl_subst);
        }
        info.ret = subst_named(&info.ret, &impl_subst);
        // Impl parameters bound by the receiver pattern are removed from the
        // call's fresh-variable list. Impl parameters that do not occur in the
        // self type (`U` in `impl<T, U> Trait<U> for Type<T>`) stay generic so
        // `instantiate_fn` can infer them from the call (v0.5 M23C 36th
        // slice).
        let split = impl_generic_count.min(info.generics.len());
        let mut generics: Vec<String> = info.generics[..split]
            .iter()
            .filter(|name| !impl_subst.contains_key(*name))
            .cloned()
            .collect();
        generics.extend(info.generics[split..].iter().cloned());
        info.generics = generics;
        let (params, ret, _map) = self.instantiate_fn(&info);
        if params.is_empty() {
            self.error(
                "E4002",
                format!("method `{}` requires a `self` receiver", method.name),
                method.span,
            );
            return ret;
        }
        self.bind_receiver(&params[0].clone(), recv_ty, &base, receiver);
        let rest = &params[1..];
        self.check_arg_count(rest.len(), args.len(), span);
        for (param, arg) in rest.iter().zip(args.iter()) {
            let ty = self.infer_expr(arg);
            self.expect(param, &ty, arg.span);
        }
        ret
    }

    fn method_on_generic(
        &mut self,
        generic: &str,
        recv_ty: &Ty,
        receiver: &Expr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        for trait_name in self.current_bounds(generic) {
            let Some(trait_info) = self.traits.get(&trait_name).cloned() else {
                continue;
            };
            let Some(def) = trait_info
                .methods
                .iter()
                .find(|def| def.name == method.name)
                .cloned()
            else {
                continue;
            };
            let self_subst = Ty::Generic(generic.to_string());
            let params = def
                .info
                .params
                .iter()
                .map(|param| subst_self(&param.ty, &self_subst))
                .collect::<Vec<_>>();
            let ret = subst_self(&def.info.ret, &self_subst);
            if params.is_empty() {
                self.error(
                    "E4002",
                    format!("method `{}` requires a `self` receiver", method.name),
                    method.span,
                );
                return ret;
            }
            let base = self.auto_deref(recv_ty);
            self.bind_receiver(&params[0].clone(), recv_ty, &base, receiver);
            let rest = &params[1..];
            self.check_arg_count(rest.len(), args.len(), span);
            for (param, arg) in rest.iter().zip(args.iter()) {
                let ty = self.infer_expr(arg);
                self.expect(param, &ty, arg.span);
            }
            return ret;
        }
        self.error(
            "E4006",
            format!(
                "method `{}` not found in the trait bounds of `{generic}`",
                method.name
            ),
            method.span,
        );
        Ty::Error
    }

    fn bind_receiver(&mut self, self_param: &Ty, recv_ty: &Ty, base: &Ty, receiver: &Expr) {
        let resolved = self.resolve(self_param);
        match resolved {
            Ty::Ref { mutable, inner } => {
                if mutable && !self.place_mutable(receiver) {
                    self.error(
                        "E5002",
                        "cannot mutably borrow an immutable value",
                        receiver.span,
                    );
                }
                if matches!(self.resolve(recv_ty), Ty::Ref { .. }) {
                    self.expect(self_param, recv_ty, receiver.span);
                } else {
                    self.expect(&inner, base, receiver.span);
                }
            }
            _ => {
                self.expect(self_param, recv_ty, receiver.span);
            }
        }
    }

    fn string_method(&mut self, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "len" | "is_empty" => {
                if method == "is_empty" {
                    self.check_arg_count(0, args.len(), span);
                    Ty::Bool
                } else {
                    self.check_arg_count(0, args.len(), span);
                    Ty::int_default()
                }
            }
            "contains" | "starts_with" | "ends_with" => {
                self.check_args_against(&[Ty::String], args, span);
                Ty::Bool
            }
            "split" => {
                self.check_args_against(&[Ty::String], args, span);
                Ty::Array(Box::new(Ty::String))
            }
            "trim" | "to_upper" | "to_lower" | "to_string" => {
                self.check_arg_count(0, args.len(), span);
                Ty::String
            }
            "parse_int" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Option(Box::new(Ty::int_default()))
            }
            "chars" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Array(Box::new(Ty::String))
            }
            _ => {
                self.error(
                    "E4006",
                    format!("type `String` has no method `{method}`"),
                    span,
                );
                Ty::Error
            }
        }
    }

    fn array_method(&mut self, elem: Ty, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "len" => {
                self.check_arg_count(0, args.len(), span);
                Ty::int_default()
            }
            "is_empty" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Bool
            }
            "push" | "set" => {
                let expected = if method == "set" {
                    vec![Ty::int_default(), elem.clone()]
                } else {
                    vec![elem.clone()]
                };
                self.check_args_against(&expected, args, span);
                Ty::Unit
            }
            "pop" | "get" => {
                if method == "get" {
                    self.check_args_against(&[Ty::int_default()], args, span);
                } else {
                    self.check_arg_count(0, args.len(), span);
                }
                Ty::Option(Box::new(elem))
            }
            "contains" => {
                self.check_args_against(&[elem], args, span);
                Ty::Bool
            }
            "slice" => {
                self.check_args_against(&[Ty::int_default(), Ty::int_default()], args, span);
                Ty::Array(Box::new(elem))
            }
            "sort" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Unit
            }
            _ => {
                self.error(
                    "E4006",
                    format!("array type has no method `{method}`"),
                    span,
                );
                Ty::Error
            }
        }
    }

    fn option_method(&mut self, inner: Ty, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "is_some" | "is_none" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Bool
            }
            "unwrap" => {
                self.check_arg_count(0, args.len(), span);
                inner
            }
            "unwrap_or" => {
                self.check_args_against(std::slice::from_ref(&inner), args, span);
                inner
            }
            "ok_or" => {
                let err = self.fresh(VarKind::Plain, span, false);
                self.check_args_against(std::slice::from_ref(&err), args, span);
                Ty::Result(Box::new(inner), Box::new(err))
            }
            _ => {
                self.error("E4006", format!("Option has no method `{method}`"), span);
                Ty::Error
            }
        }
    }

    fn result_method(&mut self, ok: Ty, err: Ty, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "is_ok" | "is_err" => {
                self.check_arg_count(0, args.len(), span);
                Ty::Bool
            }
            "unwrap" => {
                self.check_arg_count(0, args.len(), span);
                ok
            }
            "unwrap_err" => {
                self.check_arg_count(0, args.len(), span);
                err
            }
            _ => {
                self.error("E4006", format!("Result has no method `{method}`"), span);
                Ty::Error
            }
        }
    }

    fn primitive_method(&mut self, ty: &Ty, method: &str, args: &[Expr], span: Span) -> Ty {
        match method {
            "to_string" => {
                self.check_arg_count(0, args.len(), span);
                Ty::String
            }
            "abs" => {
                self.check_arg_count(0, args.len(), span);
                ty.clone()
            }
            "sqrt" => {
                self.check_arg_count(0, args.len(), span);
                ty.clone()
            }
            _ => {
                self.error(
                    "E4006",
                    format!("type `{ty}` has no method `{method}`"),
                    span,
                );
                Ty::Error
            }
        }
    }

    fn infer_field(&mut self, receiver: &Expr, field: &Ident, _span: Span) -> Ty {
        let recv_ty = self.infer_expr(receiver);
        let base = self.auto_deref(&recv_ty);
        match base {
            Ty::Struct(name, targs) => {
                let Some(info) = self.structs.get(&name).cloned() else {
                    self.error("E4005", format!("unknown struct `{name}`"), field.span);
                    return Ty::Error;
                };
                let Some(field_info) = info.fields.iter().find(|f| f.name == field.name) else {
                    self.error(
                        "E4005",
                        format!("struct `{name}` has no field `{}`", field.name),
                        field.span,
                    );
                    return Ty::Error;
                };
                if matches!(field_info.visibility, Visibility::Private)
                    && module_owner(&name) != self.current_module
                {
                    self.error(
                        "E3002",
                        format!("field `{}` is private in `{name}`", field.name),
                        field.span,
                    );
                }
                // Generic struct field types must use the *resolved* type
                // arguments; an unannotated literal leaves inference variables
                // that `subst_generics` would otherwise expose (v0.5 M23C 34th
                // slice).
                let resolved_targs: Vec<Ty> =
                    targs.iter().map(|arg| self.resolve_default(arg)).collect();
                subst_generics(&field_info.ty, &info.generics, &resolved_targs)
            }
            Ty::Enum(name, _) => {
                self.error("E4005", format!("enum `{name}` has no fields"), field.span);
                Ty::Error
            }
            Ty::Var(_) => {
                self.error(
                    "E4005",
                    format!(
                        "cannot infer the receiver type for field `{}`; add an annotation",
                        field.name
                    ),
                    field.span,
                );
                Ty::Error
            }
            Ty::Error => Ty::Error,
            other => {
                self.error(
                    "E4005",
                    format!("type `{other}` has no field `{}`", field.name),
                    field.span,
                );
                Ty::Error
            }
        }
    }

    fn infer_struct_literal(&mut self, ty: &Path, fields: &[FieldInit], span: Span) -> Ty {
        let name = ty
            .last()
            .map(|ident| ident.name.clone())
            .unwrap_or_default();
        let Some(info) = self.structs.get(&name).cloned() else {
            self.error("E3004", format!("unknown struct `{name}`"), ty.span);
            return Ty::Error;
        };
        let mut targs = Vec::new();
        for _ in &info.generics {
            targs.push(self.fresh(VarKind::Plain, span, false));
        }
        let mut provided: HashSet<String> = HashSet::new();
        for init in fields {
            provided.insert(init.name.name.clone());
            let Some(field_info) = info.fields.iter().find(|f| f.name == init.name.name) else {
                self.error(
                    "E4007",
                    format!("struct `{name}` has no field `{}`", init.name.name),
                    init.name.span,
                );
                self.infer_expr(&init.value);
                continue;
            };
            if matches!(field_info.visibility, Visibility::Private)
                && module_owner(&name) != self.current_module
            {
                self.error(
                    "E3002",
                    format!("field `{}` is private in `{name}`", init.name.name),
                    init.name.span,
                );
            }
            let expected = subst_generics(&field_info.ty, &info.generics, &targs);
            let actual = self.infer_expr(&init.value);
            self.expect(&expected, &actual, init.value.span);
        }
        for field_info in &info.fields {
            if !provided.contains(&field_info.name) && !field_info.has_default {
                self.error(
                    "E4007",
                    format!("missing field `{}` in `{name}` literal", field_info.name),
                    span,
                );
            }
        }
        Ty::Struct(name, targs)
    }

    fn infer_lambda(&mut self, params: &[Param], ret: &TypeExpr, body: &Block, span: Span) -> Ty {
        let generics = self.current_generics();
        let self_ty = self.current_self_ty();
        let mut param_tys = Vec::new();
        let mut scope: HashMap<String, Var> = HashMap::new();
        for param in params {
            let ty = match &param.ty {
                Some(ty) => self.resolve_type(ty, &generics, self_ty.as_ref()),
                None => {
                    self.error("E4003", "lambda parameters need explicit types", param.span);
                    Ty::Error
                }
            };
            scope.insert(
                param.name.name.clone(),
                Var {
                    ty: ty.clone(),
                    mutable: false,
                },
            );
            param_tys.push(ty);
        }
        let ret_ty = self.resolve_type(ret, &generics, self_ty.as_ref());
        let old_return = self
            .ctx
            .as_ref()
            .map(|ctx| ctx.return_ty.clone())
            .unwrap_or(Ty::Unit);
        if let Some(ctx) = &mut self.ctx {
            ctx.scopes.push(scope);
            ctx.return_ty = ret_ty.clone();
        }
        self.check_block(body, false);
        if let Some(ctx) = &mut self.ctx {
            ctx.return_ty = old_return;
            ctx.scopes.pop();
        }
        let _ = span;
        Ty::Fn(param_tys, Box::new(ret_ty))
    }

    fn infer_unary(&mut self, op: UnaryOp, operand: &Expr, span: Span) -> Ty {
        match op {
            UnaryOp::Ref { mutable } => {
                let ty = self.infer_expr(operand);
                if mutable && !self.place_mutable(operand) {
                    self.error(
                        "E5002",
                        "cannot mutably borrow an immutable value",
                        operand.span,
                    );
                }
                self.check_borrow_conflict(operand, mutable, span);
                Ty::Ref {
                    mutable,
                    inner: Box::new(ty),
                }
            }
            UnaryOp::Neg | UnaryOp::Pos => {
                let ty = self.infer_expr(operand);
                let resolved = self.resolve(&ty);
                if let Ty::Generic(generic) = &resolved {
                    self.require_bound(generic, "Neg", span);
                } else if !(resolved.is_numeric() || matches!(resolved, Ty::Var(_) | Ty::Error)) {
                    self.error(
                        "E4008",
                        format!(
                            "unary `{}` requires a numeric operand, found `{resolved}`",
                            if matches!(op, UnaryOp::Neg) { "-" } else { "+" }
                        ),
                        span,
                    );
                }
                resolved
            }
            UnaryOp::Not => {
                let ty = self.infer_expr(operand);
                let resolved = self.resolve(&ty);
                if let Ty::Generic(generic) = &resolved {
                    self.require_bound(generic, "Not", span);
                } else if !matches!(resolved, Ty::Bool | Ty::Var(_) | Ty::Error) {
                    self.error(
                        "E4008",
                        format!("unary `!` requires a Bool operand, found `{resolved}`"),
                        span,
                    );
                }
                Ty::Bool
            }
            UnaryOp::BitNot => {
                let ty = self.infer_expr(operand);
                let resolved = self.resolve(&ty);
                if let Ty::Generic(generic) = &resolved {
                    self.require_bound(generic, "Not", span);
                } else if !(resolved.is_integer()
                    || matches!(resolved, Ty::Bool | Ty::Var(_) | Ty::Error))
                {
                    self.error(
                        "E4008",
                        format!("unary `~` requires an integer operand, found `{resolved}`"),
                        span,
                    );
                }
                resolved
            }
        }
    }

    fn infer_binary(&mut self, left: &Expr, op: BinaryOp, right: &Expr, span: Span) -> Ty {
        let left_ty = self.infer_expr(left);
        let right_ty = self.infer_expr(right);
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let bound = match op {
                    BinaryOp::Add => "Add",
                    BinaryOp::Sub => "Sub",
                    BinaryOp::Mul => "Mul",
                    BinaryOp::Div => "Div",
                    _ => "Rem",
                };
                let left_resolved = self.resolve(&left_ty);
                let right_resolved = self.resolve(&right_ty);
                if let Ty::Generic(generic) = &left_resolved {
                    self.require_bound(generic, bound, span);
                }
                if let Ty::Generic(generic) = &right_resolved {
                    self.require_bound(generic, bound, span);
                }
                self.expect(&left_ty, &right_ty, span);
                let result = self.resolve(&left_ty);
                if matches!(op, BinaryOp::Add) && result == Ty::String {
                    return Ty::String;
                }
                if result.is_numeric() || matches!(result, Ty::Var(_) | Ty::Generic(_) | Ty::Error)
                {
                    result
                } else {
                    self.error(
                        "E4008",
                        format!(
                            "operator `{}` cannot be applied to `{result}`",
                            binary_symbol(op)
                        ),
                        span,
                    );
                    Ty::Error
                }
            }
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                self.expect(&left_ty, &right_ty, span);
                let result = self.resolve(&left_ty);
                if result.is_integer()
                    || matches!(result, Ty::Bool | Ty::Var(_) | Ty::Generic(_) | Ty::Error)
                {
                    result
                } else {
                    self.error(
                        "E4008",
                        format!(
                            "operator `{}` requires integer operands, found `{result}`",
                            binary_symbol(op)
                        ),
                        span,
                    );
                    Ty::Error
                }
            }
            BinaryOp::Shl | BinaryOp::Shr => {
                let result = self.resolve(&left_ty);
                if !(result.is_integer()
                    || matches!(result, Ty::Var(_) | Ty::Generic(_) | Ty::Error))
                {
                    self.error(
                        "E4008",
                        format!(
                            "operator `{}` requires an integer left operand, found `{result}`",
                            binary_symbol(op)
                        ),
                        span,
                    );
                }
                self.expect(&Ty::int_default(), &right_ty, right.span);
                result
            }
            BinaryOp::And | BinaryOp::Or => {
                self.expect(&Ty::Bool, &left_ty, left.span);
                self.expect(&Ty::Bool, &right_ty, right.span);
                Ty::Bool
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                self.expect(&left_ty, &right_ty, span);
                let result = self.resolve(&left_ty);
                if let Ty::Generic(generic) = &result {
                    if !(self.has_bound(generic, "Eq") || self.has_bound(generic, "Ord")) {
                        self.error(
                            "E4010",
                            format!("type parameter `{generic}` requires bound `Eq`"),
                            span,
                        );
                    }
                }
                if matches!(result, Ty::Fn(_, _)) {
                    self.error("E4008", "function values cannot be compared", span);
                }
                Ty::Bool
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                self.expect(&left_ty, &right_ty, span);
                let result = self.resolve(&left_ty);
                match &result {
                    Ty::Generic(generic) => self.require_bound(generic, "Ord", span),
                    Ty::Var(_) | Ty::Error => {}
                    Ty::Int(_) | Ty::Float(_) | Ty::Char | Ty::String => {}
                    other => self.error(
                        "E4008",
                        format!(
                            "operator `{}` requires ordered operands, found `{other}`",
                            binary_symbol(op)
                        ),
                        span,
                    ),
                }
                Ty::Bool
            }
        }
    }

    fn infer_try(&mut self, inner: &Expr, span: Span) -> Ty {
        let ty = self.infer_expr(inner);
        let resolved = self.resolve(&ty);
        let return_ty = self
            .ctx
            .as_ref()
            .map(|ctx| ctx.return_ty.clone())
            .unwrap_or(Ty::Unit);
        match resolved {
            Ty::Option(value) => {
                let return_resolved = self.resolve(&return_ty);
                if let Ty::Option(_) = return_resolved {
                    return *value;
                }
                if !matches!(return_resolved, Ty::Var(_) | Ty::Error) {
                    self.error(
                        "E4001",
                        format!("`?` on Option requires the function to return an Option, found `{return_resolved}`"),
                        span,
                    );
                }
                *value
            }
            Ty::Result(value, err) => {
                let return_resolved = self.resolve(&return_ty);
                match return_resolved {
                    Ty::Result(_, return_err) => {
                        self.expect(&return_err, &err, span);
                    }
                    Ty::Var(_) | Ty::Error => {}
                    other => self.error(
                        "E4001",
                        format!("`?` on Result requires the function to return a Result, found `{other}`"),
                        span,
                    ),
                }
                *value
            }
            Ty::Var(_) => {
                let ok = self.fresh(VarKind::Plain, span, false);
                let err = self.fresh(VarKind::Plain, span, false);
                let result_ty = Ty::Result(Box::new(ok.clone()), Box::new(err.clone()));
                self.expect(&ty, &result_ty, span);
                let return_resolved = self.resolve(&return_ty);
                if let Ty::Result(_, return_err) = return_resolved {
                    self.expect(&return_err, &err, span);
                }
                ok
            }
            other => {
                self.error(
                    "E4001",
                    format!("`?` requires an Option or Result operand, found `{other}`"),
                    span,
                );
                Ty::Error
            }
        }
    }

    // -----------------------------------------------------------------------
    // Helpers: inference, bounds, substitution
    // -----------------------------------------------------------------------

    fn fresh(&mut self, kind: VarKind, span: Span, must: bool) -> Ty {
        self.infer.fresh(kind, span, must)
    }

    fn resolve(&self, ty: &Ty) -> Ty {
        self.infer.resolve(ty)
    }

    /// Resolve a type, defaulting still-unconstrained literal variables to
    /// `Int`/`Float64`. Used when a generic struct/method type argument escapes
    /// into a monomorphic position before end-of-function finalisation (v0.5
    /// M23C 34th slice).
    fn resolve_default(&self, ty: &Ty) -> Ty {
        let resolved = self.resolve(ty);
        match &resolved {
            Ty::Var(id) => match self.infer.unresolved_kind(*id) {
                Some(VarKind::IntLit) => Ty::int_default(),
                Some(VarKind::FloatLit) => Ty::float_default(),
                _ => resolved,
            },
            _ => resolved,
        }
    }

    fn auto_deref(&self, ty: &Ty) -> Ty {
        let mut current = self.resolve(ty);
        loop {
            match current {
                Ty::Ref { inner, .. } => current = self.resolve(&inner),
                other => return other,
            }
        }
    }

    fn expect(&mut self, expected: &Ty, found: &Ty, span: Span) -> bool {
        let expected_resolved = self.resolve(expected);
        let found_resolved = self.resolve(found);
        match self.infer.unify(&expected_resolved, &found_resolved) {
            Ok(true) => true,
            _ => {
                let expected_final = self.resolve(expected);
                let found_final = self.resolve(found);
                if !expected_final.is_error() && !found_final.is_error() {
                    self.diagnostics.push(
                        Diagnostic::error("E4001", "type mismatch", span)
                            .note("expected", expected_final.to_string())
                            .note("found", found_final.to_string()),
                    );
                }
                false
            }
        }
    }

    fn check_arg_count(&mut self, expected: usize, found: usize, span: Span) {
        if expected != found {
            self.error(
                "E4002",
                format!("expected {expected} argument(s), found {found}"),
                span,
            );
        }
    }

    fn check_args_against(&mut self, expected: &[Ty], args: &[Expr], span: Span) {
        self.check_arg_count(expected.len(), args.len(), span);
        for (param, arg) in expected.iter().zip(args.iter()) {
            let ty = self.infer_expr(arg);
            self.expect(param, &ty, arg.span);
        }
    }

    fn has_bound(&self, generic: &str, bound: &str) -> bool {
        self.current_bounds(generic).iter().any(|b| b == bound)
    }

    fn require_bound(&mut self, generic: &str, bound: &str, span: Span) {
        if !self.has_bound(generic, bound) {
            self.error(
                "E4010",
                format!("type parameter `{generic}` requires bound `{bound}`"),
                span,
            );
        }
    }

    fn check_bounds(&mut self, info: &FnInfo, map: &HashMap<String, Ty>, span: Span) {
        for (generic, bounds) in &info.bounds {
            let Some(ty) = map.get(generic) else {
                continue;
            };
            let resolved = self.resolve(ty);
            let concrete = match &resolved {
                Ty::Var(id) => match self.infer.unresolved_kind(*id) {
                    Some(VarKind::IntLit) => Some(Ty::int_default()),
                    Some(VarKind::FloatLit) => Some(Ty::float_default()),
                    _ => None,
                },
                Ty::Error => None,
                other => Some(other.clone()),
            };
            let Some(concrete) = concrete else {
                continue;
            };
            for bound in bounds {
                if !self.implements(&concrete, bound) {
                    self.error(
                        "E4010",
                        format!("type `{concrete}` does not satisfy bound `{bound}`"),
                        span,
                    );
                }
            }
        }
    }

    fn implements(&self, ty: &Ty, bound: &str) -> bool {
        match ty {
            Ty::Error => true,
            Ty::Generic(generic) => self.current_bounds(generic).iter().any(|b| b == bound),
            Ty::Struct(name, _) | Ty::Enum(name, _) => self
                .impls
                .iter()
                .any(|info| info.self_name == *name && info.trait_name.as_deref() == Some(bound)),
            Ty::Int(_) | Ty::Float(_) => matches!(
                bound,
                "Eq" | "Ord" | "Add" | "Sub" | "Mul" | "Div" | "Rem" | "Neg" | "Not"
            ),
            Ty::Bool => matches!(bound, "Eq" | "Ord" | "Not"),
            Ty::Char | Ty::String => matches!(bound, "Eq" | "Ord"),
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // Mutability / borrow helpers
    // -----------------------------------------------------------------------

    fn place_mutable(&self, expr: &Expr) -> bool {
        self.place_info(expr).0
    }

    fn place_info(&self, expr: &Expr) -> (bool, Option<Ty>) {
        match &expr.kind {
            ExprKind::Paren(inner) => self.place_info(inner),
            ExprKind::Path(path) => {
                if path.segments.len() == 1 {
                    let name = &path.segments[0].name;
                    if let Some(var) = self.lookup_var(name) {
                        (var.mutable, Some(var.ty))
                    } else if let Some(ty) = self.consts.get(name) {
                        (false, Some(ty.clone()))
                    } else {
                        (false, None)
                    }
                } else {
                    (false, None)
                }
            }
            ExprKind::SelfExpr => {
                if let Some(var) = self.lookup_var("self") {
                    return (var.mutable, Some(var.ty));
                }
                let Some(self_ty) = self.current_self_ty() else {
                    return (false, None);
                };
                let mut ty = self_ty;
                let mut mutable = false;
                loop {
                    match ty {
                        Ty::Ref { mutable: m, inner } => {
                            mutable |= m;
                            ty = *inner;
                        }
                        other => return (mutable, Some(other)),
                    }
                }
            }
            ExprKind::Field { receiver, field } => {
                let (recv_mutable, recv_ty) = self.place_info(receiver);
                let Some(recv_ty) = recv_ty else {
                    return (false, None);
                };
                let base = self.auto_deref(&recv_ty);
                if let Ty::Struct(name, targs) = base {
                    if let Some(info) = self.structs.get(&name) {
                        if let Some(field_info) = info.fields.iter().find(|f| f.name == field.name)
                        {
                            return (
                                recv_mutable && field_info.mutable,
                                Some(subst_generics(&field_info.ty, &info.generics, &targs)),
                            );
                        }
                    }
                }
                (false, None)
            }
            ExprKind::Index { target, .. } => {
                let (target_mutable, target_ty) = self.place_info(target);
                let Some(target_ty) = target_ty else {
                    return (false, None);
                };
                match self.auto_deref(&target_ty) {
                    Ty::Array(elem) | Ty::ArrayN(elem, _) => (target_mutable, Some(*elem)),
                    Ty::String => (false, Some(Ty::Char)),
                    _ => (false, None),
                }
            }
            _ => (false, None),
        }
    }

    /// Report a conflict against a borrow that is still live because it was
    /// stored in an (illegal) local binding. Messages match
    /// [`Self::check_call_borrows`] so duplicate diagnostics at the same span
    /// collapse in the final dedup pass.
    fn check_borrow_conflict(&mut self, operand: &Expr, mutable: bool, span: Span) {
        let Some(key) = place_key(operand) else {
            return;
        };
        let conflict = self
            .ctx
            .as_ref()
            .map(|ctx| {
                ctx.borrows
                    .iter()
                    .any(|borrow| borrow.key == key && (borrow.mutable || mutable))
            })
            .unwrap_or(false);
        if !conflict {
            return;
        }
        if mutable {
            self.error("E5001", format!("conflicting borrows of `{key}`"), span);
        } else {
            self.error(
                "E5001",
                format!("`{key}` is mutably borrowed elsewhere in this call"),
                span,
            );
        }
    }

    /// Remember a borrow that was stored into a local binding so later
    /// statements see it as live until the binding's scope ends.
    fn record_active_borrow(&mut self, operand: &Expr, mutable: bool) {
        let Some(key) = place_key(operand) else {
            return;
        };
        if let Some(ctx) = &mut self.ctx {
            let depth = ctx.scopes.len();
            ctx.borrows.push(ActiveBorrow {
                key,
                mutable,
                depth,
            });
        }
    }

    fn check_call_borrows(&mut self, args: &[Expr]) {
        let mut mutable: HashMap<String, Span> = HashMap::new();
        let mut immutable: HashSet<String> = HashSet::new();
        for arg in args {
            if let ExprKind::Unary {
                op: UnaryOp::Ref { mutable: is_mut },
                operand,
            } = &arg.kind
            {
                let Some(key) = place_key(operand) else {
                    continue;
                };
                if *is_mut {
                    if mutable.contains_key(&key) || immutable.contains(&key) {
                        self.error("E5001", format!("conflicting borrows of `{key}`"), arg.span);
                    }
                    mutable.insert(key, arg.span);
                } else {
                    if mutable.contains_key(&key) {
                        self.error(
                            "E5001",
                            format!("`{key}` is mutably borrowed elsewhere in this call"),
                            arg.span,
                        );
                    }
                    immutable.insert(key);
                }
            } else if let Some(key) = place_key(arg) {
                if mutable.contains_key(&key) {
                    self.error(
                        "E5001",
                        format!("`{key}` is mutably borrowed elsewhere in this call"),
                        arg.span,
                    );
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Diagnostics
    // -----------------------------------------------------------------------

    fn error(&mut self, code: &'static str, message: impl Into<String>, span: Span) {
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Canonical module key encoded in a lowered declaration name (`math::add`).
fn module_owner(name: &str) -> String {
    name.split_once("::")
        .map(|(key, _)| key.to_string())
        .unwrap_or_default()
}

/// Validate a declared `extern "lib" fn` library name (v0.6.2): no path
/// separators, drive/argument separators, whitespace or relative dots. The
/// mirror lives in `compiler-tess/src/70_sema.tess::is_valid_extern_library`.
fn is_valid_extern_library(library: &str) -> bool {
    if library.is_empty() || library == "." || library == ".." {
        return false;
    }
    !library.chars().any(|ch| {
        matches!(ch, '/' | '\\' | ':' | ' ' | '\t' | '\r' | '\n')
    })
}

/// Scalar types allowed in `extern fn` system-library signatures (v0.6.1).
fn is_extern_ffi_type(ty: &Ty) -> bool {
    matches!(ty, Ty::Int(IntTy::I64) | Ty::Float(FloatTy::F64))
}

fn simple_fn(params: Vec<Ty>, ret: Ty) -> FnInfo {
    let params = params
        .into_iter()
        .enumerate()
        .map(|(index, ty)| ParamInfo {
            name: format!("arg{index}"),
            ty,
        })
        .collect();
    FnInfo {
        generics: vec![],
        bounds: HashMap::new(),
        params,
        ret,
        span: Span::default(),
        visibility: Visibility::Public,
        is_extern: false,
    }
}

/// Generic builtin signature (`std::vec`): `params`/`ret` mention
/// `Ty::Generic` names from `generics`, and `call_fn` instantiates them from
/// the argument types exactly like a user-defined generic function.
fn generic_fn(generics: Vec<&str>, params: Vec<Ty>, ret: Ty) -> FnInfo {
    let params = params
        .into_iter()
        .enumerate()
        .map(|(index, ty)| ParamInfo {
            name: format!("arg{index}"),
            ty,
        })
        .collect();
    FnInfo {
        generics: generics.into_iter().map(|name| name.to_string()).collect(),
        bounds: HashMap::new(),
        params,
        ret,
        span: Span::default(),
        visibility: Visibility::Public,
        is_extern: false,
    }
}

fn fn_ty(info: &FnInfo) -> Ty {
    Ty::Fn(
        info.params.iter().map(|p| p.ty.clone()).collect(),
        Box::new(info.ret.clone()),
    )
}

fn generics_of(generics: &Option<Generics>) -> Vec<String> {
    generics
        .as_ref()
        .map(|g| g.params.iter().map(|p| p.name.name.clone()).collect())
        .unwrap_or_default()
}

fn bounds_of(
    generics: &Option<Generics>,
    where_clause: Option<&WhereClause>,
) -> HashMap<String, Vec<String>> {
    let mut bounds: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(generics) = generics {
        for param in &generics.params {
            let entry = bounds.entry(param.name.name.clone()).or_default();
            for bound in &param.bounds {
                if let Some(last) = bound.last() {
                    entry.push(last.name.clone());
                }
            }
        }
    }
    if let Some(where_clause) = where_clause {
        for predicate in &where_clause.predicates {
            let entry = bounds.entry(predicate.name.name.clone()).or_default();
            for bound in &predicate.bounds {
                if let Some(last) = bound.last() {
                    entry.push(last.name.clone());
                }
            }
        }
    }
    bounds.retain(|_, value| !value.is_empty());
    bounds
}

fn is_reserved_type(name: &str) -> bool {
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
            | "Float"
            | "Float32"
            | "Float64"
            | "Option"
            | "Result"
    )
}

fn is_prelude_fn(name: &str) -> bool {
    matches!(name, "print" | "eprint" | "eprintln" | "panic" | "assert") || is_unsafe_builtin(name)
}

/// True for the M21A memory intrinsics; they may only be called from inside an
/// `unsafe` block.
pub(crate) fn is_unsafe_builtin(name: &str) -> bool {
    matches!(
        name,
        "ptr_from_int"
            | "ptr_to_int"
            | "ptr_add"
            | "load_u8"
            | "store_u8"
            | "load_i64"
            | "store_i64"
            | "memcpy"
            | "memmove"
            | "memset"
    )
}

/// Type signatures of the unsafe memory intrinsics, expressed with the
/// prelude `Int`/`Unit` types.
fn unsafe_builtin_signatures(int: &Ty, unit: &Ty) -> Vec<(String, Vec<Ty>, Ty)> {
    let i = || int.clone();
    let u = || unit.clone();
    vec![
        ("ptr_from_int".to_string(), vec![i()], i()),
        ("ptr_to_int".to_string(), vec![i()], i()),
        ("ptr_add".to_string(), vec![i(), i()], i()),
        ("load_u8".to_string(), vec![i()], i()),
        ("store_u8".to_string(), vec![i(), i()], u()),
        ("load_i64".to_string(), vec![i()], i()),
        ("store_i64".to_string(), vec![i(), i()], u()),
        ("memcpy".to_string(), vec![i(), i(), i()], u()),
        ("memmove".to_string(), vec![i(), i(), i()], u()),
        ("memset".to_string(), vec![i(), i(), i()], u()),
    ]
}

fn type_path_args(ty: &TypeExpr) -> Vec<TypeExpr> {
    match &ty.kind {
        TypeExprKind::Path { args, .. } => args.clone(),
        _ => Vec::new(),
    }
}

fn type_path_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, .. } => path.last().map(|ident| ident.name.clone()),
        _ => None,
    }
}

fn path_text(path: &Path) -> String {
    path.segments
        .iter()
        .map(|segment| segment.name.as_str())
        .collect::<Vec<_>>()
        .join("::")
}

fn int_literal_ty(text: &str, infer: &mut Infer, span: Span) -> Ty {
    let cleaned = text.replace('_', "");
    for suffix in ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"] {
        if cleaned.ends_with(suffix) {
            if let Some(int) = IntTy::from_suffix(suffix) {
                return Ty::Int(int);
            }
        }
    }
    infer.fresh(VarKind::IntLit, span, false)
}

fn parse_int_literal(text: &str) -> Option<u64> {
    let cleaned = text.replace('_', "");
    let stripped = ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"]
        .iter()
        .find_map(|suffix| cleaned.strip_suffix(suffix))
        .unwrap_or(&cleaned);
    let (radix, digits) = if let Some(rest) = stripped.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = stripped.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = stripped.strip_prefix("0o") {
        (8, rest)
    } else {
        (10, stripped)
    };
    u64::from_str_radix(digits, radix).ok()
}

fn binary_symbol(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

fn subst_named(ty: &Ty, map: &HashMap<String, Ty>) -> Ty {
    match ty {
        Ty::Generic(name) => map.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Ty::Array(inner) => Ty::Array(Box::new(subst_named(inner, map))),
        Ty::ArrayN(inner, len) => Ty::ArrayN(Box::new(subst_named(inner, map)), *len),
        Ty::Option(inner) => Ty::Option(Box::new(subst_named(inner, map))),
        Ty::Result(ok, err) => Ty::Result(
            Box::new(subst_named(ok, map)),
            Box::new(subst_named(err, map)),
        ),
        Ty::Ref { mutable, inner } => Ty::Ref {
            mutable: *mutable,
            inner: Box::new(subst_named(inner, map)),
        },
        Ty::Fn(params, ret) => Ty::Fn(
            params.iter().map(|p| subst_named(p, map)).collect(),
            Box::new(subst_named(ret, map)),
        ),
        Ty::Struct(name, args) => Ty::Struct(
            name.clone(),
            args.iter().map(|a| subst_named(a, map)).collect(),
        ),
        Ty::Enum(name, args) => Ty::Enum(
            name.clone(),
            args.iter().map(|a| subst_named(a, map)).collect(),
        ),
        other => other.clone(),
    }
}

/// Match an impl self-type pattern (`Box<T>`) against the resolved receiver
/// base name and type arguments, binding impl-level parameters into `out`.
fn match_impl_pattern(
    pattern: &Ty,
    type_name: &str,
    actual_targs: &[Ty],
    generics: &[String],
    out: &mut HashMap<String, Ty>,
) -> bool {
    match pattern {
        Ty::Struct(name, args) | Ty::Enum(name, args) => {
            name == type_name
                && args.len() == actual_targs.len()
                && args
                    .iter()
                    .zip(actual_targs)
                    .all(|(p, a)| match_type_pattern(p, a, generics, out))
        }
        _ => false,
    }
}

fn match_type_pattern(
    pattern: &Ty,
    actual: &Ty,
    generics: &[String],
    out: &mut HashMap<String, Ty>,
) -> bool {
    match pattern {
        Ty::Generic(name) if generics.iter().any(|g| g == name) => {
            if let Some(existing) = out.get(name) {
                existing == actual
            } else {
                out.insert(name.clone(), actual.clone());
                true
            }
        }
        Ty::Struct(n1, a1) => matches!(actual, Ty::Struct(n2, a2) if n1 == n2
            && a1.len() == a2.len()
            && a1.iter().zip(a2).all(|(p, a)| match_type_pattern(p, a, generics, out))),
        Ty::Enum(n1, a1) => matches!(actual, Ty::Enum(n2, a2) if n1 == n2
            && a1.len() == a2.len()
            && a1.iter().zip(a2).all(|(p, a)| match_type_pattern(p, a, generics, out))),
        Ty::Array(inner) => match actual {
            Ty::Array(actual) => match_type_pattern(inner, actual, generics, out),
            _ => false,
        },
        Ty::ArrayN(inner, n) => match actual {
            Ty::ArrayN(actual, m) => {
                n == m && match_type_pattern(inner, actual, generics, out)
            }
            _ => false,
        },
        Ty::Option(inner) => matches!(actual, Ty::Option(actual)
            if match_type_pattern(inner, actual, generics, out)),
        Ty::Result(ok, err) => matches!(actual, Ty::Result(a, b)
            if match_type_pattern(ok, a, generics, out)
                && match_type_pattern(err, b, generics, out)),
        Ty::Ref { mutable, inner } => matches!(actual, Ty::Ref { mutable: m, inner: a }
            if mutable == m && match_type_pattern(inner, a, generics, out)),
        Ty::Fn(params, ret) => match actual {
            Ty::Fn(actual_params, actual_ret) => {
                params.len() == actual_params.len()
                    && params
                        .iter()
                        .zip(actual_params)
                        .all(|(p, a)| match_type_pattern(p, a, generics, out))
                    && match_type_pattern(ret, actual_ret, generics, out)
            }
            _ => false,
        },
        other => other == actual,
    }
}

fn subst_generics(ty: &Ty, generics: &[String], args: &[Ty]) -> Ty {
    if generics.is_empty() {
        return ty.clone();
    }
    let map = generics
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect::<HashMap<_, _>>();
    subst_named(ty, &map)
}

fn subst_self(ty: &Ty, self_ty: &Ty) -> Ty {
    let mut map = HashMap::new();
    map.insert("Self".to_string(), self_ty.clone());
    subst_named(ty, &map)
}

/// True when `ty` stores a reference value. Function types are excluded: a
/// `fn(&T)` signature mentions a borrow but does not store one.
fn ty_contains_ref_value(ty: &Ty) -> bool {
    match ty {
        Ty::Ref { .. } => true,
        Ty::Array(inner) | Ty::ArrayN(inner, _) | Ty::Option(inner) => ty_contains_ref_value(inner),
        Ty::Result(ok, err) => ty_contains_ref_value(ok) || ty_contains_ref_value(err),
        Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().any(ty_contains_ref_value),
        _ => false,
    }
}

fn place_key(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Paren(inner) => place_key(inner),
        ExprKind::SelfExpr => Some("self".to_string()),
        ExprKind::Path(path) => Some(path_text(path)),
        ExprKind::Field { receiver, field } => {
            Some(format!("{}.{}", place_key(receiver)?, field.name))
        }
        ExprKind::Index { target, .. } => Some(format!("{}[]", place_key(target)?)),
        _ => None,
    }
}
